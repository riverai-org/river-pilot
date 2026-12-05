import { useEffect, useRef, useState } from 'react';
import { act, backend } from './api';
import { localTimestamp } from './Timestamp';
import type { WorktreeCleanup, WorktreeCleanupReport } from './types';

/** The waits Settings offers; a value set in the file shows as its own choice. */
const WAITS: [number, string][] = [
  [0, 'At the next hourly check'],
  [1, '1 hour'],
  [24, '1 day (default)'],
  [72, '3 days'],
  [168, '1 week'],
];

const KEEPS: Record<WorktreeCleanup['keep'], [string, string]> = {
  uncommittedChanges: [
    'Uncommitted changes (default)',
    'Tracked edits and untracked files keep a worktree. Ignored files, such as build output and .env, are deleted with it.',
  ],
  anyLocalFiles: [
    'Any local files',
    'Ignored files keep a worktree too, except dependency caches and build output such as node_modules, target, .venv and __pycache__.',
  ],
};

/** How often Settings reads the report while Clean up now runs, and for how long at most. */
export const RUN_POLL_MS = 2_000;
const RUN_POLL_LIMIT_MS = 15 * 60_000;

function waitLabel(hours: number) {
  return WAITS.find(([value]) => value === hours)?.[1] ?? `${hours} hours`;
}

/** "3 minutes ago", for the last check. */
function ago(at: string, now: number) {
  const minutes = Math.max(0, Math.round((now - new Date(at).getTime()) / 60_000));
  if (minutes < 1) return 'just now';
  if (minutes < 60) return minutes === 1 ? '1 minute ago' : `${minutes} minutes ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return hours === 1 ? '1 hour ago' : `${hours} hours ago`;
  return localTimestamp(at) ?? at;
}

function plural(count: number, one: string) {
  return `${count} ${one}${count === 1 ? '' : 's'}`;
}

export function WorktreeCleanupSettings({ current }: { current: WorktreeCleanup }) {
  // A change shows at once and holds until its save settles; the saved config then arrives as `current`.
  const [pending, setPending] = useState<Partial<WorktreeCleanup> | null>(null);
  const settings = { ...current, ...pending };
  const saving = pending !== null;
  const merged = settings.merged;
  const [error, setError] = useState('');
  const [report, setReport] = useState<WorktreeCleanupReport | null>(null);
  const [running, setRunning] = useState(false);
  const [runError, setRunError] = useState('');
  const [now, setNow] = useState(() => Date.now());
  const mounted = useRef(true);
  // Set again on every mount: StrictMode runs each effect's cleanup once before the real mount.
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // The report is read while the setting is on, then each minute, since a sweep runs on its own.
  useEffect(() => {
    if (!merged) return;
    let live = true;
    const read = () =>
      void backend<WorktreeCleanupReport | null>('worktree_cleanup_report', {})
        .then((loaded) => {
          if (!live) return;
          setReport(loaded);
          setNow(Date.now());
        })
        .catch((error) => live && setRunError(String(error)));
    read();
    const tick = window.setInterval(read, 60_000);
    return () => {
      live = false;
      window.clearInterval(tick);
    };
  }, [merged]);

  async function save(patch: Partial<WorktreeCleanup>) {
    setPending(patch);
    setError('');
    try {
      await act({ action: 'set_config', patch: { worktreeCleanup: patch } });
    } catch (error) {
      setError(String(error));
    } finally {
      setPending(null);
    }
  }

  // The sweep runs in the background, since removing large folders can outlast a request;
  // its report lands when it finishes.
  async function run() {
    setRunError('');
    setRunning(true);
    const before = report?.finishedAt;
    try {
      await backend('worktree_cleanup_run', {});
      for (let waited = 0; waited < RUN_POLL_LIMIT_MS && mounted.current; waited += RUN_POLL_MS) {
        await new Promise((resolve) => setTimeout(resolve, RUN_POLL_MS));
        const latest = await backend<WorktreeCleanupReport | null>('worktree_cleanup_report', {});
        if (latest && latest.finishedAt !== before) {
          if (mounted.current) {
            setReport(latest);
            setNow(Date.now());
          }
          return;
        }
      }
    } catch (error) {
      if (mounted.current) setRunError(String(error));
    } finally {
      if (mounted.current) setRunning(false);
    }
  }

  const folder = (path: string) => path.slice(path.lastIndexOf('/') + 1) || path;
  const waits = WAITS.some(([value]) => value === settings.afterHours)
    ? WAITS
    : [...WAITS, [settings.afterHours, waitLabel(settings.afterHours)] as [number, string]];

  return (
    <div className="worktree-cleanup">
      <label className="check" data-search="worktreeCleanup.merged">
        <input
          type="checkbox"
          checked={settings.merged}
          disabled={saving}
          onChange={(event) => void save({ merged: event.target.checked })}
        />
        <span>Remove merged worktrees</span>
      </label>
      <p className="muted">
        Removes a thread’s worktree once its pull request has merged and the threads using it have
        been idle for the time below. The branch and the thread stay; the thread’s next message
        recreates the worktree in the same folder, on a new branch off the default branch.
      </p>
      {settings.merged && (
        <>
          <label data-search="worktreeCleanup.afterHours" data-setting-part>
            <span>Remove after the merge and the last turn</span>
            <select
              value={settings.afterHours}
              disabled={saving}
              onChange={(event) => void save({ afterHours: Number(event.target.value) })}
            >
              {waits.map(([value, label]) => (
                <option key={value} value={value}>
                  {label}
                </option>
              ))}
            </select>
          </label>
          <label data-search="worktreeCleanup.keep" data-setting-part>
            <span>Keep worktrees that have</span>
            <select
              value={settings.keep}
              disabled={saving}
              onChange={(event) =>
                void save({ keep: event.target.value as WorktreeCleanup['keep'] })
              }
            >
              {Object.entries(KEEPS).map(([value, [label]]) => (
                <option key={value} value={value}>
                  {label}
                </option>
              ))}
            </select>
          </label>
          <p className="muted">{KEEPS[settings.keep][1]}</p>
          <div className="worktree-cleanup-run" data-setting-part>
            <span className="muted" role="status">
              {running
                ? 'Checking worktrees…'
                : report?.error
                  ? `The check ${ago(report.finishedAt, now)} failed: ${report.error}`
                  : report
                    ? `Last checked ${ago(report.finishedAt, now)}: ${plural(report.removed, 'worktree')} removed, ${report.kept} kept${report.failed ? `, ${report.failed} failed` : ''}.`
                    : 'Not checked yet. River Pilot checks a few minutes after it starts, then hourly.'}
            </span>
            <button
              type="button"
              disabled={running || saving}
              onClick={() => {
                void run();
              }}
            >
              Clean up now
            </button>
          </div>
          {report && report.entries.length > 0 && (
            <details className="worktree-cleanup-report" data-setting-part>
              <summary>Show worktrees</summary>
              <ul>
                {report.entries.map((entry) => (
                  <li key={entry.path} data-outcome={entry.outcome}>
                    <span className="worktree-cleanup-outcome">{entry.outcome}</span>
                    <span className="worktree-cleanup-path" title={entry.path}>
                      {folder(entry.path)}
                    </span>
                    <span className="worktree-cleanup-reason">
                      {entry.reason}
                      {entry.threads.length > 0 &&
                        ` · ${entry.threads.map((thread) => thread.title).join(', ')}`}
                    </span>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </>
      )}
      {error && <p role="alert">{error}</p>}
      {runError && <p role="alert">{runError}</p>}
    </div>
  );
}
