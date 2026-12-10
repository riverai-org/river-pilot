import { memo, useEffect, useMemo, useState } from 'react';
import type { Destination } from './destinations';
import { formatGap } from './HostChip';
import { hostName, useHosts } from './hosts';
import { openNeeds } from './NeedsYou';
import { ThreadIndicator, threadIndicatorState, workingLabel } from './ThreadIndicator';
import { PrIcon } from './ThreadPullRequests';
import { isRunning } from './threadStatus';
import { localTimestamp } from './Timestamp';
import type { NeedsHuman, Status, Thread, ThreadActivity } from './types';

/** Rows the thread table draws before "Show more", and how many each press adds. */
export const OVERVIEW_PAGE = 50;

/** Threads still in play: not deleted and not retired. */
const live = (thread: Thread) => !thread.deleted && thread.placement !== 'retired';

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;

/** The threads a question or an approval is open in: the ones the Inbox counts. */
function askingThreads(needs: readonly NeedsHuman[]): Set<string> {
  return new Set(
    openNeeds(needs).flatMap((need) =>
      need.kind === 'question' || need.kind === 'approval' ? [need.threadId] : [],
    ),
  );
}

/** The Overview's totals, each from the threads and needs this window holds. */
export function overviewCounts(threads: readonly Thread[], needs: readonly NeedsHuman[]) {
  const threadsLive = threads.filter(live);
  const working = threadsLive.filter((thread) => isRunning(thread.status));
  const open = openNeeds(needs);
  return {
    working: working.length,
    onTools: working.filter((thread) => thread.waitingOnTools && thread.runningTools?.length)
      .length,
    needsYou: open.length,
    questions: open.filter((need) => need.kind === 'question').length,
    approvals: open.filter((need) => need.kind === 'approval').length,
    waiting: threadsLive.filter((thread) => thread.status === 'delegating').length,
  };
}

/** The four totals across the top. Needs you and Open pull requests open their pages. */
export function OverviewCards({
  threads,
  needs,
  prs,
  open,
}: {
  threads: Thread[];
  needs: NeedsHuman[];
  /** From the last status page; absent until it arrives. */
  prs?: { open: number; green: number };
  open(destination: Destination): void;
}) {
  const counts = useMemo(() => overviewCounts(threads, needs), [threads, needs]);
  return (
    <div className="overview-cards" role="group" aria-label="Totals">
      <div className="overview-stat" data-stat="working">
        <span className="overview-stat-name">
          <span className="status-dot running" aria-hidden="true" />
          Working
        </span>
        <strong>{counts.working}</strong>
        <small>{counts.onTools > 0 && `${counts.onTools} waiting on tools`}</small>
      </div>
      <button
        type="button"
        className="overview-stat"
        data-stat="needs-you"
        data-waiting={counts.needsYou > 0 || undefined}
        onClick={() => {
          open('inbox');
        }}
      >
        <span className="overview-stat-name">
          <span className="status-dot waiting" aria-hidden="true" />
          Needs you
        </span>
        <strong>{counts.needsYou}</strong>
        <small>
          {[
            counts.questions > 0 && plural(counts.questions, 'question', 'questions'),
            counts.approvals > 0 && plural(counts.approvals, 'approval', 'approvals'),
          ]
            .filter(Boolean)
            .join(' · ')}
        </small>
      </button>
      <div className="overview-stat" data-stat="waiting">
        <span className="overview-stat-name">
          <span className="status-dot idle" aria-hidden="true" />
          Waiting
        </span>
        <strong>{counts.waiting}</strong>
        <small>{counts.waiting > 0 && 'on other threads'}</small>
      </div>
      <button
        type="button"
        className="overview-stat"
        data-stat="prs-open"
        onClick={() => {
          open('prs');
        }}
      >
        <span className="overview-stat-name">
          <PrIcon tone="unknown" />
          Open pull requests
        </span>
        <strong>{prs?.open}</strong>
        <small>{prs && prs.green > 0 && `${prs.green} with green checks`}</small>
      </button>
    </div>
  );
}

type Column = 'title' | 'state' | 'host' | 'model' | 'changes' | 'used';
export interface OverviewSort {
  column: Column;
  descending: boolean;
}

const COLUMNS: { id: Column; name: string }[] = [
  { id: 'title', name: 'Thread' },
  { id: 'state', name: 'State' },
  { id: 'host', name: 'Host' },
  { id: 'model', name: 'Model' },
  { id: 'changes', name: 'Changes' },
  { id: 'used', name: 'Last used' },
];

/** Where a state sorts when the table is ordered by what needs attention. */
const ATTENTION: Record<Status, number> = {
  waiting: 0,
  failed: 1,
  disconnected: 1,
  running: 2,
  delegating: 3,
  killed: 4,
  idle: 5,
};

export interface OverviewRow {
  thread: Thread;
  /** The state in words: the indicator's own label, or "Needs you". */
  state: string;
  asking: boolean;
  attention: number;
  host: string;
  changed: number;
}

/** One row per live thread, unsorted. */
export function overviewRows(
  threads: readonly Thread[],
  needs: readonly NeedsHuman[],
  host: (thread: Thread) => string,
  activity: Record<string, ThreadActivity> = {},
): OverviewRow[] {
  const asking = askingThreads(needs);
  return threads.filter(live).map((thread) => {
    const waits = asking.has(thread.id);
    const edits = activity[thread.id];
    return {
      thread,
      state: waits ? 'Needs you' : threadIndicatorState(indicatorOf(thread)).label,
      asking: waits,
      attention: waits ? 0 : ATTENTION[thread.status],
      host: host(thread),
      changed: edits ? edits.added + edits.removed : 0,
    };
  });
}

const indicatorOf = (thread: Thread) => ({
  status: thread.status,
  unread: false,
  working: workingLabel(thread),
  sleep: thread.sleep,
  persistent: thread.persistent,
  queuePaused: thread.queuePaused,
});

const newestFirst = (a: OverviewRow, b: OverviewRow) =>
  (b.thread.lastUsedAt ?? '').localeCompare(a.thread.lastUsedAt ?? '');

const comparators: Record<Column, (a: OverviewRow, b: OverviewRow) => number> = {
  title: (a, b) => a.thread.title.localeCompare(b.thread.title),
  state: (a, b) => a.attention - b.attention || a.state.localeCompare(b.state),
  host: (a, b) => a.host.localeCompare(b.host),
  model: (a, b) => a.thread.model.localeCompare(b.thread.model),
  changes: (a, b) => b.changed - a.changed,
  used: newestFirst,
};

/** `rows` in the order `sort` asks for; ties fall to the newest used. */
export function sortOverviewRows(rows: readonly OverviewRow[], sort: OverviewSort): OverviewRow[] {
  const compare = comparators[sort.column];
  const sign = sort.descending ? -1 : 1;
  return [...rows].sort((a, b) => sign * compare(a, b) || newestFirst(a, b));
}

/**
 * Every live thread in a table. A header sorts by its column and a row opens
 * its thread. It draws a bounded number of rows, so a host with hundreds of
 * threads costs the same to show as one with a few.
 */
export const OverviewThreads = memo(function OverviewThreads({
  threads,
  needs,
  activity,
  openThread,
}: {
  threads: Thread[];
  needs: NeedsHuman[];
  activity?: Record<string, ThreadActivity>;
  openThread(id: string): void;
}) {
  const hosts = useHosts();
  const [sort, setSort] = useState<OverviewSort>({ column: 'state', descending: false });
  const [limit, setLimit] = useState(OVERVIEW_PAGE);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);
  const rows = useMemo(
    () => overviewRows(threads, needs, (thread) => hostName(thread, hosts), activity),
    [threads, needs, hosts, activity],
  );
  const sorted = useMemo(() => sortOverviewRows(rows, sort), [rows, sort]);
  const placed = useMemo(
    () => ({
      backlog: threads.filter((thread) => !thread.deleted && thread.placement === 'backlog').length,
      retired: threads.filter((thread) => !thread.deleted && thread.placement === 'retired').length,
    }),
    [threads],
  );
  const shown = sorted.slice(0, limit);
  return (
    <section className="overview-card overview-threads" aria-label="Threads">
      <header>
        <h2>Threads</h2>
        <span className="muted">
          {[
            plural(rows.length, 'thread', 'threads'),
            placed.backlog > 0 && `${placed.backlog} in Backlog`,
            placed.retired > 0 && `${placed.retired} retired, not listed`,
          ]
            .filter(Boolean)
            .join(' · ')}
        </span>
      </header>
      <div className="overview-table">
        <table>
          <thead>
            <tr>
              <th data-column="indicator" aria-hidden="true" />
              {COLUMNS.map(({ id, name }) => (
                <th
                  key={id}
                  scope="col"
                  data-column={id}
                  aria-sort={
                    sort.column !== id ? undefined : sort.descending ? 'descending' : 'ascending'
                  }
                >
                  <button
                    type="button"
                    onClick={() => {
                      setSort({
                        column: id,
                        descending: sort.column === id && !sort.descending,
                      });
                    }}
                  >
                    {name}
                  </button>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {shown.map(({ thread, state, asking, host }) => {
              const edits = activity?.[thread.id];
              const used = thread.lastUsedAt ? Date.parse(thread.lastUsedAt) : NaN;
              return (
                <tr
                  key={thread.id}
                  data-thread={thread.id}
                  data-status={thread.status}
                  data-asking={asking || undefined}
                  onClick={() => openThread(thread.id)}
                >
                  <td data-column="indicator">
                    <ThreadIndicator {...indicatorOf(thread)} host={thread.host} />
                  </td>
                  <td data-column="title">
                    <button
                      type="button"
                      className={thread.untitled ? 'untitled' : undefined}
                      title={thread.title}
                    >
                      {thread.title}
                    </button>
                  </td>
                  <td data-column="state">{state}</td>
                  <td data-column="host">{host}</td>
                  <td data-column="model">{thread.model}</td>
                  <td data-column="changes">
                    {edits && edits.added + edits.removed > 0 && (
                      <>
                        <span className="added">+{edits.added}</span>{' '}
                        <span className="removed">−{edits.removed}</span>
                      </>
                    )}
                  </td>
                  <td data-column="used">
                    {Number.isFinite(used) && (
                      <time
                        dateTime={new Date(used).toISOString()}
                        title={localTimestamp(thread.lastUsedAt)}
                      >
                        {formatGap(now - used)}
                      </time>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
        {sorted.length > shown.length && (
          <button
            type="button"
            className="overview-more"
            onClick={() => setLimit(limit + OVERVIEW_PAGE)}
          >
            Show {Math.min(OVERVIEW_PAGE, sorted.length - shown.length)} more
          </button>
        )}
      </div>
    </section>
  );
});
