import { hostOf, useHostDirectory, useOwnerSilence } from './hosts';
import { useThreadSpinner } from './threadSpinner';
import type { Status, Thread } from './types';
import { formatWakeTime, sleepLabel } from './threadSleep';
import { threadShape } from './threadShape';

const labels: Record<Status, string> = {
  idle: 'Idle',
  running: 'Working',
  waiting: 'Waiting for input',
  delegating: 'Waiting on threads',
  failed: 'Failed',
  disconnected: 'Disconnected',
  killed: 'Stopped',
};

/** The word the app uses for a status. */
export const statusLabel = (status: Status) => labels[status];

/** "Working", or what the turn waits on when only tool calls are running. */
export function workingLabel(thread: Pick<Thread, 'runningTools' | 'waitingOnTools'>): string {
  const count = thread.runningTools?.length ?? 0;
  return thread.waitingOnTools && count
    ? `Waiting on ${count} ${count === 1 ? 'tool' : 'tools'}`
    : 'Working';
}

export function threadIndicatorState({
  status,
  unread,
  alerts = 0,
  draft,
  parent,
  delegation,
  acknowledged,
  delegatedStatus,
  sleep,
  persistent,
  nudge,
  queuePaused = false,
  working = 'Working',
  waitingOn,
}: {
  working?: string;
  /** What a delegating or idle thread waits on, in words. */
  waitingOn?: string;
  status: Status;
  unread: boolean;
  alerts?: number;
  draft?: string;
  parent?: string;
  delegation?: Thread['delegation'];
  acknowledged?: Thread['acknowledged'];
  sleep?: Thread['sleep'];
  persistent?: Thread['persistent'];
  nudge?: Thread['nudge'];
  queuePaused?: boolean;
  delegatedStatus?: 'working' | 'blocked' | 'ready';
}) {
  const statusLabel =
    status === 'running'
      ? working
      : status === 'delegating' || status === 'idle'
        ? (waitingOn ?? labels[status])
        : labels[status];
  // A delegated child's result awaits review unless the parent acknowledged
  // it: an acknowledged standing child is result_ready with nothing to review.
  const awaitingReview = delegation === 'result_ready' && !acknowledged;
  const state =
    delegation === 'finished'
      ? 'Finished'
      : awaitingReview && status === 'idle'
        ? 'Awaiting parent review'
        : statusLabel;
  const waiting = (status === 'idle' || status === 'delegating') && delegatedStatus;
  const review = status === 'idle' && ((awaitingReview && !waiting) || waiting === 'ready');
  const armedTick = persistent && sleep && !sleep.pending && sleep.tick ? sleep : undefined;
  const armed = Boolean(armedTick);
  const armedNextTick = armedTick ? formatWakeTime(armedTick.until) : undefined;
  const armedPrefix =
    status === 'failed' && persistent?.retryAfter
      ? 'Persistent · quota cooldown'
      : 'Persistent · armed';
  const armedLabel = armedNextTick ? `${armedPrefix} · next tick ${armedNextTick}` : armedPrefix;
  const paused = Boolean(persistent && status === 'idle' && queuePaused && !sleep);
  const sleeping = sleep && !sleep.pending && !armed;
  const running = status === 'running' && !sleeping;
  const hasAlert = status === 'idle' && !sleeping && !armed && !paused && alerts > 0;
  const openTask =
    status === 'idle' && !sleeping && !armed && !paused && !hasAlert && !!nudge?.task
      ? nudge.task
      : undefined;
  const waits = status === 'idle' && Boolean(waitingOn);
  const hasDraft =
    status === 'idle' &&
    !waits &&
    !unread &&
    !parent &&
    !waiting &&
    !sleeping &&
    !armed &&
    !paused &&
    !hasAlert &&
    !openTask &&
    !!draft?.trim();
  const label = hasAlert
    ? `${alerts} undismissed ${alerts === 1 ? 'alert' : 'alerts'}${unread ? ' · Unread' : ''}`
    : openTask
      ? `Idle with open task · ${openTask}${unread ? ' · Unread' : ''}`
      : hasDraft
        ? 'Unsent draft'
        : armed
          ? `${armedLabel}${unread ? ' · Unread' : ''}`
          : paused
            ? `Persistent · paused${unread ? ' · Unread' : ''}`
            : sleeping
              ? `${sleepLabel(sleep)}${unread ? ' · Unread' : ''}`
              : status === 'delegating' && waitingOn
                ? `${waitingOn}${unread ? ' · Unread' : ''}`
                : waiting
                  ? `${
                      {
                        working: 'Waiting on delegated work',
                        blocked: 'Delegated work needs attention',
                        ready: 'Subagents awaiting review',
                      }[waiting]
                    }${unread ? ' · Unread' : ''}`
                  : parent
                    ? `Requested by ${parent} · ${state}${unread ? ' · Unread' : ''}`
                    : unread
                      ? status === 'idle' && !waits
                        ? 'Unread'
                        : `${statusLabel} · Unread`
                      : statusLabel;
  return {
    label,
    sleeping,
    running,
    hasDraft,
    hasAlert,
    openTask,
    armed,
    paused,
    review,
    waiting,
    waits,
  };
}

export function ThreadIndicator({
  nativeTooltip = true,
  host,
  ...props
}: Parameters<typeof threadIndicatorState>[0] & { nativeTooltip?: boolean; host?: string }) {
  const { status, unread } = props;
  const link = useHostDirectory((hosts) =>
    status === 'running' && host ? hostOf({ host }, hosts) : null,
  );
  const silent = useOwnerSilence(link, 'threshold') !== null;
  const indicator = threadIndicatorState(
    silent ? { ...props, working: `${link?.name} not responding` } : props,
  );
  const { label, sleeping, hasDraft, hasAlert, openTask, armed, paused, review, waiting, waits } =
    indicator;
  const running = indicator.running && !silent;
  const { shape, tone, detail, unreadBadge } = threadShape({
    status,
    unread,
    running,
    silent,
    sleeping: Boolean(sleeping),
    armed,
    paused,
    hasAlert,
    openTask: Boolean(openTask),
    review,
    subthreads: waiting || undefined,
    waits,
  });
  const workingOrIdle = shape === 'arc' || shape === 'ring' || shape === 'dot';
  const arc = useThreadSpinner(shape === 'arc');
  return (
    <span
      className={`thread-indicator ${sleeping ? 'sleeping' : status}${silent ? ' host-silent' : ''}${unread ? ' unread' : ''}${hasDraft ? ' draft' : ''}${hasAlert ? ' alert' : ''}${openTask ? ' open-task' : ''}${armed ? ' armed' : ''}${paused ? ' persistent-paused' : ''}${review ? ' review' : ''}${waiting === 'blocked' ? ' blocked' : ''}`}
      data-shape={shape}
      data-tone={tone}
      role="img"
      aria-label={label}
      title={nativeTooltip ? label : undefined}
    >
      {workingOrIdle && (
        // Working and idle swap by visibility, so a turn starting or ending
        // repaints the row without replacing its glyphs. Rotating a 16x16 <svg>
        // CSS box keeps transform-origin at 50% 50% across WebKit zoom levels
        // and promotes rotation to the GPU compositor.
        <svg
          ref={arc}
          className="thread-status-glyph thread-spinner-arc"
          data-indicator="spinner"
          data-visible={shape === 'arc'}
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          aria-hidden="true"
        >
          <circle
            cx="8"
            cy="8"
            r="5"
            strokeWidth="2"
            strokeLinecap="round"
            pathLength="100"
            strokeDasharray="75 25"
          />
        </svg>
      )}
      <svg
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
        aria-hidden="true"
      >
        {workingOrIdle ? (
          <>
            <circle
              className="thread-status-glyph"
              data-indicator="idle"
              data-visible={shape !== 'arc'}
              cx="8"
              cy="8"
              r="4.25"
              stroke={unread ? 'none' : 'currentColor'}
            />
            {unread && (
              <circle
                className="thread-unread-dot thread-unread-center"
                cx="8"
                cy="8"
                // Inside the arc the dot stays a clear ring's width away from it.
                r={shape === 'arc' ? 3 : 5}
              />
            )}
          </>
        ) : shape === 'dashed-ring' ? (
          <circle
            data-indicator={detail}
            cx="8"
            cy="8"
            r="4.25"
            pathLength="24"
            strokeDasharray="2.4 1.6"
          />
        ) : shape === 'diamond' ? (
          <path
            data-indicator={detail}
            d="M8 3 13 8 8 13 3 8Z"
            fill="currentColor"
            strokeWidth="1"
            strokeLinejoin="round"
          />
        ) : (
          <rect
            data-indicator={detail}
            x="3"
            y="3"
            width="10"
            height="10"
            rx="2"
            fill="currentColor"
            stroke="none"
          />
        )}
        {unreadBadge && <circle className="thread-unread-dot" cx="13" cy="3" r="2.5" />}
      </svg>
    </span>
  );
}
