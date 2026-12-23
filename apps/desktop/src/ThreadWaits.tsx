import { Fragment, memo, useContext, useId, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ThreadTooltip, useThreadTooltips } from './ThreadTooltip';
import { OpenThread, ThreadTitles } from './hooks';
import { ThreadReference } from './ThreadReference';
import type { OutstandingRequest, Status, WaitingFor } from './types';

export type WaitState = 'queued' | 'active' | 'question';

export interface ThreadWait {
  threadId: string;
  requests: { id: string; state: WaitState; summary: string }[];
  /** The worst request state: a pending question outranks active outranks queued. */
  state: WaitState;
}

const rank: Record<WaitState, number> = { queued: 0, active: 1, question: 2 };

const waitStateLabel: Record<WaitState, string> = {
  queued: 'Request queued',
  active: 'Request active',
  question: 'Waiting on a question',
};

/** One entry per target thread, in first-request order. `blocked` names the
 * threads waiting on the user's answer. */
export function groupWaits(
  requests: OutstandingRequest[],
  blocked: ReadonlySet<string>,
): ThreadWait[] {
  const waits = new Map<string, ThreadWait>();
  for (const request of requests) {
    const state: WaitState =
      request.state === 'active' && blocked.has(request.threadId) ? 'question' : request.state;
    let wait = waits.get(request.threadId);
    if (!wait) {
      wait = { threadId: request.threadId, requests: [], state };
      waits.set(request.threadId, wait);
    }
    wait.requests.push({ id: request.id, state, summary: request.summary });
    if (rank[state] > rank[wait.state]) wait.state = state;
  }
  return [...waits.values()];
}

export function threadWaitLabel(
  requests: OutstandingRequest[],
  titles: Record<string, string>,
): string {
  const targets = [...new Set(requests.map((request) => request.threadId))];
  if (!targets.length) return 'Waiting on threads';
  const first = titles[targets[0]] || 'Unavailable thread';
  return `Waiting on ${first}${targets.length > 1 ? ` + ${targets.length - 1} more` : ''}`;
}

/** What an idle thread still waits for; undefined when nothing is left, or while it is not idle.
 *  A linked computer that hides a thread from this one says only that it waits. */
export function waitingForLabel(
  { status, waitingFor: waiting }: { status?: Status | null; waitingFor?: WaitingFor | null },
  titles: Record<string, string>,
): string | undefined {
  if (status !== 'idle' || !waiting) return undefined;
  if (waiting.thread) {
    const title = titles[waiting.thread];
    return title ? `Waiting on ${title}` : 'Waiting';
  }
  if (waiting.text) return `Waiting for ${waiting.text}`;
  if (!waiting.prs?.length) return 'Waiting';
  return `Waiting to merge PR ${waiting.prs.map((number) => `#${number}`).join(', ')}`;
}

const key = (threadId: string) => `river-pilot:thread-waits:${threadId}`;

export const ThreadWaits = memo(function ThreadWaits({
  threadId,
  requests,
  blocked,
}: {
  threadId: string;
  requests: OutstandingRequest[];
  blocked: ReadonlySet<string>;
}) {
  const titles = useContext(ThreadTitles);
  const openThread = useContext(OpenThread);
  const container = useRef<HTMLDetailsElement>(null);
  const tooltipPrefix = useId();
  useThreadTooltips(container, requests.length > 0);
  const [expanded, setExpanded] = useState(() => localStorage.getItem(key(threadId)) === 'open');
  if (!requests.length) return null;
  const waits = groupWaits(requests, blocked);
  return (
    <details
      ref={container}
      className="thread-waits trace"
      aria-busy="true"
      open={expanded}
      onToggle={(event) => {
        const open = event.currentTarget.open;
        setExpanded(open);
        localStorage.setItem(key(threadId), open ? 'open' : 'closed');
      }}
    >
      <summary>
        <strong className="shimmer">Waiting on</strong>
        <span className="thread-wait-chips">
          {waits.map((wait) => {
            const title = titles[wait.threadId];
            const tooltipTitle = title || `Unavailable thread: ${wait.threadId}`;
            const lines = wait.requests.map(
              (request) => `${request.id} · ${waitStateLabel[request.state].toLowerCase()}`,
            );
            const tooltipId = `${tooltipPrefix}-${wait.threadId}`;
            return (
              <Fragment key={wait.threadId}>
                {createPortal(
                  <ThreadTooltip
                    id={tooltipId}
                    thread={{ id: wait.threadId, title: tooltipTitle }}
                    status={waitStateLabel[wait.state]}
                    details={lines}
                  />,
                  document.body,
                )}
                <button
                  type="button"
                  className={`message-reference thread-wait-chip ${wait.state}`}
                  data-thread={wait.threadId}
                  data-state={wait.state}
                  disabled={!title || !openThread}
                  title={!title || !openThread ? [tooltipTitle, ...lines].join('\n') : undefined}
                  aria-describedby={tooltipId}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    openThread?.(wait.threadId);
                  }}
                >
                  <span>{title || 'Unavailable thread'}</span>
                  {wait.requests.length > 1 && (
                    <span className="thread-wait-count">×{wait.requests.length}</span>
                  )}
                  {wait.state === 'question' && (
                    <span
                      className="thread-branch-attention"
                      role="img"
                      aria-label="Waiting on a question"
                    >
                      !
                    </span>
                  )}
                </button>
              </Fragment>
            );
          })}
        </span>
      </summary>
      {expanded &&
        waits.flatMap((wait) =>
          wait.requests.map((request) => (
            <div className="thread-wait" key={request.id} data-request-id={request.id}>
              <div className="thread-wait-row">
                <ThreadReference id={wait.threadId} />
                <span className="tool-subject">{waitStateLabel[request.state]}</span>
              </div>
              <p className="thread-wait-summary">
                {request.summary || 'Awaiting the thread’s result.'}
              </p>
            </div>
          )),
        )}
    </details>
  );
});
