import { memo, useEffect, useState, type ReactNode } from 'react';
import { workflow, type ThreadPatch } from './api';
import { formatGap, RECONNECT_GRACE_MS, safeElapsedMs } from './HostChip';
import { hostLabel, hostMigration, hostName, hostOf, isHostRefusal, useHosts } from './hosts';
import { resumeClicked } from './SessionRestore';
import { isQuotaCooldown, threadNotice, type ThreadNoticeKind } from './noticeKind';
import { formatWakeTime, sleepLabel } from './threadSleep';
import type { TranscriptStale } from './transcripts';
import type { Thread } from './types';

const icons: Record<ThreadNoticeKind, ReactNode> = {
  moved: (
    <>
      <rect x="2.5" y="3" width="11" height="7.5" rx="1.5" />
      <path d="M6 13.5h4M8 10.5v3" />
    </>
  ),
  retired: (
    <>
      <rect x="2" y="3" width="12" height="3" rx="1" />
      <path d="M3.5 6v6.5h9V6M6.5 9h3" />
    </>
  ),
  sleeping: <path d="M13 9.5A5.5 5.5 0 0 1 6.5 3a5.5 5.5 0 1 0 6.5 6.5Z" />,
  stopped: <rect x="4" y="4" width="8" height="8" rx="1.5" />,
};

/**
 * One strip at the top of a thread that says why it is not working and
 * offers the action that changes that. It shows one state at a time, in the
 * order `threadNotice` sets.
 *
 * The strip is a row of its own above the transcript, so the transcript's
 * viewport gets shorter from the top while it shows. The strip never scrolls
 * the transcript: a viewport that follows the latest row keeps that row where
 * it is, the same way it does when a panel under it changes height.
 */
export const ThreadNotice = memo(function ThreadNotice({
  thread,
  stale,
  save,
  fail,
}: {
  thread: Thread;
  stale?: TranscriptStale;
  save(patch: ThreadPatch): Promise<Thread>;
  fail(error: unknown): void;
}) {
  // The action already sent, so its button answers the press on the next frame.
  const [sent, setSent] = useState<ThreadNoticeKind>();
  const hosts = useHosts();
  const ownerLink = hostOf(thread, hosts);
  const remote = !!thread.host && thread.host !== hosts.self.id;
  const migration = hostMigration(ownerLink);
  const migrating = migration ? ownerLink : null;
  const isMigrating = migrating !== null;
  const incompatible =
    ownerLink?.state === 'incompatible' && !isHostRefusal(ownerLink, hosts.self.shared ?? false)
      ? ownerLink
      : null;
  const [now, setNow] = useState(() => Date.now());
  const downSince =
    !isMigrating &&
    ownerLink &&
    (ownerLink.state === 'connecting' || ownerLink.state === 'reconnecting')
      ? ownerLink.since
      : undefined;
  useEffect(() => {
    if (!isMigrating) return;
    const immediate = setTimeout(() => setNow(Date.now()), 0);
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      clearTimeout(immediate);
      clearInterval(timer);
    };
  }, [isMigrating]);
  useEffect(() => {
    if (!downSince) return;
    const parsed = Date.parse(downSince);
    const wait = Number.isFinite(parsed)
      ? Math.max(0, parsed + RECONNECT_GRACE_MS - Date.now())
      : 0;
    const timer = setTimeout(() => setNow(Date.now()), wait);
    return () => clearTimeout(timer);
  }, [downSince]);

  if (migrating) {
    const label = hostName(thread, hosts);
    const m = migrating.migration;
    const pct = m?.percent !== undefined ? Math.min(100, Math.max(0, m.percent)) : undefined;
    const refNow =
      m?.updatedAt !== undefined && Number.isFinite(m.updatedAt) && m.updatedAt > 0
        ? Math.max(now, m.updatedAt * 1000)
        : now;
    const elapsedMs = safeElapsedMs(refNow, m?.startedAt, migrating.since);
    const elapsed = elapsedMs !== null ? formatGap(elapsedMs) : '';
    const phaseLabel = m?.phaseLabel || 'Migrating to River Pilot';
    const detail = m?.detail || 'Preserving threads and workspace history';
    const reason =
      m?.reason ||
      'Your threads and workspaces stay intact and resume automatically as soon as the new daemon starts.';
    return (
      <div className="thread-notice-slot">
        <div
          className="thread-notice thread-notice-migration"
          role="status"
          aria-label="Host migration progress"
          data-kind="migrating"
        >
          <div className="thread-notice-migration-head">
            <span className="status-dot connecting" aria-hidden="true" />
            <strong>
              Migrating {label} to River Pilot — {phaseLabel}
            </strong>
            <span className="thread-notice-migration-pct">
              {[pct !== undefined ? `${pct}%` : undefined, elapsed || undefined]
                .filter(Boolean)
                .join(' · ')}
            </span>
          </div>
          <div
            className="thread-notice-migration-track"
            role="progressbar"
            aria-label={`Migration progress for ${label}`}
            aria-valuenow={pct}
            aria-valuemin={0}
            aria-valuemax={100}
          >
            <div
              className={`thread-notice-migration-fill${pct === undefined ? ' indeterminate' : ''}`}
              style={
                pct !== undefined ? { width: `${Math.min(100, Math.max(3, pct))}%` } : undefined
              }
            />
          </div>
          <div className="thread-notice-migration-meta">
            <span>{detail}</span>
            <span>Auto-reconnecting</span>
          </div>
          <p className="thread-notice-migration-why">
            <strong>Why it&rsquo;s taking a moment:</strong> {reason}
          </p>
        </div>
      </div>
    );
  }

  if (incompatible) {
    const label = hostName(thread, hosts);
    const titleText = `${label} needs a River Pilot update.`;
    const detailText =
      incompatible.error ||
      'Waiting for the host to finish upgrading, or open Settings → Hosts to update it now.';
    return (
      <div className="thread-notice-slot">
        <div
          className="thread-notice"
          role="status"
          aria-label="Host status"
          data-kind="incompatible"
        >
          <svg className="thread-notice-icon" viewBox="0 0 16 16" aria-hidden="true">
            <circle cx="8" cy="8" r="6" />
            <path d="M8 5v3.5M8 11h.01" />
          </svg>
          <p className="thread-notice-text" title={`${titleText} ${detailText}`}>
            <strong>{titleText}</strong>
            <span> {detailText}</span>
          </p>
        </div>
      </div>
    );
  }

  const kind = threadNotice(thread);
  if (!kind && remote && ownerLink?.state !== 'incompatible') {
    const label =
      (stale?.host ? hostLabel(stale.host, hosts) : undefined) || hostName(thread, hosts);
    const downElapsed = downSince ? safeElapsedMs(now, undefined, downSince) : null;
    const linkDownPastGrace =
      !!ownerLink &&
      (ownerLink.state === 'connecting' || ownerLink.state === 'reconnecting') &&
      (downElapsed === null || downElapsed >= RECONNECT_GRACE_MS);
    const syncing =
      !linkDownPastGrace &&
      ((ownerLink?.state === 'connected' && ownerLink.synced === false) ||
        stale?.state === 'syncing' ||
        stale?.state === 'fetching' ||
        (!!stale && !stale.state));
    const offline =
      !syncing &&
      (linkDownPastGrace || (stale?.state === 'offline' && ownerLink?.state !== 'connected'));
    if (syncing || offline) {
      const titleText = syncing
        ? `Not up to date — syncing with ${label}…`
        : `${label} is unreachable.`;
      const detailText = syncing
        ? 'Showing cached messages while newer ones load.'
        : 'Not up to date; showing cached messages.';
      return (
        <div className="thread-notice-slot">
          <div
            className="thread-notice thread-freshness"
            role="status"
            aria-label="Thread sync status"
            data-kind={syncing ? 'syncing' : 'offline'}
          >
            <span
              className={`status-dot ${syncing ? 'connecting' : 'failed'}`}
              aria-hidden="true"
            />
            <p className="thread-notice-text" title={`${titleText} ${detailText}`}>
              <strong>{titleText}</strong>
              <span> {detailText}</span>
            </p>
          </div>
        </div>
      );
    }
  }

  if (!kind) return null;
  const run = (request: Promise<unknown>) => {
    setSent(kind);
    void request.catch(fail).finally(() => setSent(undefined));
  };
  const busy = sent === kind;
  let title: string;
  let detail = '';
  let action: ReactNode = null;
  switch (kind) {
    case 'moved':
      // No button: the window has no way to show the copy on the other host.
      title = `${thread.movedTo?.pending ? 'Moving' : 'Moved'} to ${thread.movedTo?.name}.`;
      detail = 'Read-only here.';
      break;
    case 'retired':
      title = 'Retired.';
      // Only a top-level thread moves between placements.
      if (!thread.parent) {
        detail = 'Restore moves it to Active.';
        action = (
          <button
            disabled={busy}
            onClick={() => {
              run(save({ id: thread.id, placement: 'active' }));
            }}
          >
            {busy ? 'Restoring…' : 'Restore'}
          </button>
        );
      }
      break;
    case 'sleeping':
      title = `${sleepLabel(thread.sleep!)}.`;
      detail = thread.sleep!.reminder;
      action = (
        <button
          disabled={busy}
          onClick={() => {
            run(workflow(thread.id, 'wake_thread'));
          }}
        >
          {busy ? 'Waking…' : 'Wake now'}
        </button>
      );
      break;
    case 'stopped': {
      const quotaCooldown = isQuotaCooldown(thread);
      const nextTick =
        quotaCooldown && thread.sleep?.until ? formatWakeTime(thread.sleep.until) : undefined;
      title = thread.stoppedByAll
        ? 'Stopped by Stop All Threads.'
        : quotaCooldown
          ? nextTick
            ? `Quota limit reached — next tick ${nextTick}.`
            : 'Quota limit reached.'
          : 'Disconnected.';
      detail = quotaCooldown
        ? 'Resume clears the cooldown and tries again now.'
        : 'Resume continues the unfinished work from the saved conversation.';
      action = (
        <button
          disabled={busy}
          onClick={() => {
            run(resumeClicked(thread.id));
          }}
        >
          {busy ? 'Resuming…' : 'Resume'}
        </button>
      );
      break;
    }
  }
  return (
    <div className="thread-notice-slot">
      <div className="thread-notice" role="status" aria-label="Thread state" data-kind={kind}>
        <svg className="thread-notice-icon" viewBox="0 0 16 16" aria-hidden="true">
          {icons[kind]}
        </svg>
        <p className="thread-notice-text" title={detail ? `${title} ${detail}` : title}>
          <strong>{title}</strong>
          {detail && <span> {detail}</span>}
        </p>
        {action}
      </div>
    </div>
  );
});
