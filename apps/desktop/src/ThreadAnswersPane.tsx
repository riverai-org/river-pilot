import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { Markdown } from './Markdown';
import {
  autoAckAnswersOnJump,
  clearAckAllResume,
  effectiveAnswerAcked,
  effectiveUnackedCount,
  formatShortAge,
  pendingAckAllResumeCursor,
  refreshThreadAnswers,
  setAnswerAcks,
  useThreadAnswers,
  type ThreadAnswerEntry,
  type ThreadAnswersFilter,
} from './threadAnswers';
import type { Thread } from './types';
import './thread-answers.css';

function CheckIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3.5 8.5 6.5 11.5 12.5 4.5" />
    </svg>
  );
}

function DoubleCheckIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M1.8 8.6 4.4 11.2 9.8 5.2M7.2 11.2 13.8 4.6" />
    </svg>
  );
}

function JumpIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M3 5.5h7.5a2.5 2.5 0 0 1 0 5H6.5M5.5 3 3 5.5 5.5 8" />
    </svg>
  );
}

function UndoIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="11"
      height="11"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M4.5 6.5H10a3 3 0 1 1 0 6H7.5M6.5 4 4 6.5 6.5 9" />
    </svg>
  );
}

function QuestionIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="8" cy="8" r="5.75" />
      <path d="M6.4 6.3a1.7 1.7 0 0 1 3.2.7c0 1.1-1.6 1.3-1.6 2.3M8 11.4h.01" />
    </svg>
  );
}

function ClockIcon() {
  return (
    <svg
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <circle cx="8" cy="8" r="5.5" />
      <path d="M8 5v3.2l2 1.2" />
    </svg>
  );
}

function rowTag(entry: ThreadAnswerEntry): { className: string; label: string } {
  if (entry.kind === 'user-question') {
    return { className: 'working', label: 'Unanswered Q' };
  }
  if (entry.kind === 'agent-question') {
    return entry.pending
      ? { className: 'decision', label: 'Agent question' }
      : { className: 'resolved', label: 'Decision answered' };
  }
  return entry.source === 'notify_user'
    ? { className: 'notify', label: '↳ Mid-turn' }
    : { className: 'reply', label: 'Final reply' };
}

/** Turns Markdown prose into a compact single-flow excerpt for 2–3 line clamped rows. */
export function excerptPlainText(raw: string): string {
  const lines = raw
    .replace(/```[^\n]*\n?([\s\S]*?)```/g, (_match, code: string) =>
      code.replace(/\s+/g, ' ').trim(),
    )
    .split(/\r?\n/)
    .map((line) =>
      line
        .trim()
        .replace(/^#{1,6}\s+/, '')
        .replace(/^>\s?/, '')
        .replace(/^[-*+]\s+/, '')
        .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
        .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
        .replace(/`([^`]+)`/g, '$1')
        .replace(/(\*\*|__)(.*?)\1/g, '$2')
        .replace(/(^|\s)([*_])(\S(?:.*?\S)?)\2(?=\s|[.,;:!?)]|$)/g, '$1$3')
        .trim(),
    )
    .filter(Boolean);
  return lines.join(' · ').replace(/\s+/g, ' ').trim();
}

function looksLong(entry: ThreadAnswerEntry): boolean {
  const answer = entry.answer ?? '';
  const question = entry.question ?? '';
  return (
    Boolean(entry.truncated) || answer.length > 175 || answer.includes('\n') || question.length > 95
  );
}

export function ThreadAnswersPane({
  thread,
  active,
  openDocument,
  onJumpToItem,
}: {
  thread: Thread;
  active: boolean;
  openDocument?: (path: string) => void;
  onJumpToItem?: (threadId: string, itemId: string) => void;
}) {
  const state = useThreadAnswers(thread.id, active);
  const autoAckMode = autoAckAnswersOnJump.use();
  const autoAckOnJump = autoAckMode === 'on';

  const [filter, setFilter] = useState<ThreadAnswersFilter>('all');
  const [selectedId, setSelectedId] = useState<string>();
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});
  const [recentlyAckedInFilter, setRecentlyAckedInFilter] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [ackAllSession, setAckAllSession] = useState<{
    threadId: string;
    ids: string[];
    incomplete: boolean;
  } | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const listRef = useRef<HTMLDivElement>(null);

  const undoAckAllIds =
    ackAllSession && ackAllSession.threadId === thread.id && ackAllSession.ids.length > 0
      ? ackAllSession.ids
      : null;
  const ackAllIncomplete = Boolean(
    ackAllSession && ackAllSession.threadId === thread.id && ackAllSession.incomplete,
  );

  useEffect(() => {
    if (!active) return;
    const interval = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(interval);
  }, [active]);

  const data = state.data;
  const entries = data?.entries ?? [];

  const resolvedEntries = entries.map((entry) => ({
    entry,
    acked: effectiveAnswerAcked(thread.id, thread.host, entry),
  }));

  const unackedCount = effectiveUnackedCount(thread.id, thread.host, data);
  const ackAllResumeCursor = pendingAckAllResumeCursor(thread.id, thread.host);
  const hasIncompleteAckAll = ackAllIncomplete || ackAllResumeCursor !== undefined;
  const countsPartial = Boolean(data?.countsPartial);
  const unackedLabel =
    countsPartial && unackedCount > 0 ? `${unackedCount}+` : String(unackedCount);
  const questionsCount = resolvedEntries.filter(
    ({ entry }) => entry.kind !== 'answer' || Boolean(entry.question),
  ).length;

  const visibleEntries =
    filter === 'all'
      ? resolvedEntries
      : filter === 'unacked'
        ? resolvedEntries.filter(
            ({ entry, acked }) => entry.ackable && (!acked || recentlyAckedInFilter.has(entry.id)),
          )
        : resolvedEntries.filter(({ entry }) => entry.kind !== 'answer' || Boolean(entry.question));

  const openQuestions =
    filter === 'questions'
      ? visibleEntries.filter(
          ({ entry }) =>
            entry.kind === 'user-question' ||
            (entry.kind === 'agent-question' && Boolean(entry.pending)),
        )
      : [];
  const openQuestionSet = new Set(openQuestions);
  const answeredQuestions =
    filter === 'questions' ? visibleEntries.filter((item) => !openQuestionSet.has(item)) : [];
  const displayEntries =
    filter === 'questions' ? [...openQuestions, ...answeredQuestions] : visibleEntries;

  const activeSelection =
    selectedId && displayEntries.some(({ entry }) => entry.id === selectedId)
      ? selectedId
      : displayEntries[0]?.entry.id;

  const switchFilter = (next: ThreadAnswersFilter) => {
    if (next !== filter) setRecentlyAckedInFilter(new Set());
    setFilter(next);
  };

  const handleToggleAck = (entry: ThreadAnswerEntry, currentAcked: boolean) => {
    if (!entry.ackable) return;
    const nextAcked = !currentAcked;
    setAckAllSession(null);
    if (filter === 'unacked') {
      setRecentlyAckedInFilter((prev) => {
        const next = new Set(prev);
        if (nextAcked) next.add(entry.id);
        else next.delete(entry.id);
        return next;
      });
    }
    void setAnswerAcks(thread.id, thread.host, [{ id: entry.id, acked: nextAcked }]);
  };

  const handleSelectAndJump = (entry: ThreadAnswerEntry, currentAcked: boolean) => {
    setSelectedId(entry.id);
    if (autoAckOnJump && entry.ackable && !currentAcked) {
      setAckAllSession(null);
      if (filter === 'unacked') {
        setRecentlyAckedInFilter((prev) => {
          const next = new Set(prev);
          next.add(entry.id);
          return next;
        });
      }
      void setAnswerAcks(thread.id, thread.host, [{ id: entry.id, acked: true }]);
    }
    onJumpToItem?.(thread.id, entry.id);
  };

  const handleAckAll = () => {
    if (unackedCount === 0 && !hasIncompleteAckAll) return;
    const targetThreadId = thread.id;
    const resuming = hasIncompleteAckAll;
    setRecentlyAckedInFilter(new Set());
    void setAnswerAcks(targetThreadId, thread.host, [], { ackAll: true }).then(
      ({ updatedIds, incomplete }) => {
        setAckAllSession((prev) => {
          const prevIds = resuming && prev?.threadId === targetThreadId ? prev.ids : [];
          const mergedIds = [...new Set([...prevIds, ...updatedIds])];
          if (mergedIds.length === 0 && !incomplete) return null;
          return {
            threadId: targetThreadId,
            ids: mergedIds,
            incomplete: Boolean(incomplete),
          };
        });
      },
    );
  };

  const handleUndoAckAll = () => {
    if (!undoAckAllIds || undoAckAllIds.length === 0) return;
    const ids = undoAckAllIds;
    setAckAllSession(null);
    clearAckAllResume(thread.id, thread.host);
    void setAnswerAcks(
      thread.id,
      thread.host,
      ids.map((id) => ({ id, acked: false })),
    );
  };

  const focusRow = (id: string) => {
    if (!listRef.current) return;
    const rows = listRef.current.querySelectorAll<HTMLElement>('[data-answer-id]');
    for (const row of rows) {
      if (row.dataset.answerId === id) {
        row.focus({ preventScroll: true });
        return;
      }
    }
  };

  const handleListKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (displayEntries.length === 0) return;
    const idx = displayEntries.findIndex(({ entry }) => entry.id === activeSelection);
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      const next = displayEntries[Math.min(displayEntries.length - 1, idx < 0 ? 0 : idx + 1)];
      if (next) {
        handleSelectAndJump(next.entry, next.acked);
        focusRow(next.entry.id);
      }
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      const prev = displayEntries[Math.max(0, idx <= 0 ? 0 : idx - 1)];
      if (prev) {
        handleSelectAndJump(prev.entry, prev.acked);
        focusRow(prev.entry.id);
      }
    } else if (event.key === 'Enter') {
      const target = event.target instanceof Element ? event.target : null;
      if (target instanceof HTMLButtonElement) return;
      const current = displayEntries[idx];
      if (current) {
        event.preventDefault();
        handleSelectAndJump(current.entry, current.acked);
      }
    } else if (event.key === 'a' || event.key === 'A') {
      const target = event.target instanceof Element ? event.target : null;
      if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) return;
      const current = displayEntries[idx];
      if (current?.entry.ackable) {
        event.preventDefault();
        handleToggleAck(current.entry, current.acked);
      }
    }
  };

  const renderRow = (entry: ThreadAnswerEntry, acked: boolean, questionsMode: boolean) => {
    const isSelected = activeSelection === entry.id;
    const isUnacked =
      (entry.ackable && !acked) || (entry.kind === 'agent-question' && Boolean(entry.pending));
    const isAcked = (entry.ackable && acked) || (entry.kind === 'agent-question' && !entry.pending);
    const expanded = Boolean(expandedIds[entry.id]);
    const tag = rowTag(entry);
    const age = formatShortAge(entry.at, nowMs);
    const expandable = looksLong(entry);

    return (
      <div
        key={entry.id}
        data-answer-id={entry.id}
        role="option"
        aria-selected={isSelected}
        tabIndex={isSelected ? 0 : -1}
        className={`thread-answers-row${isSelected ? ' selected' : ''}${isUnacked ? ' is-unacked' : ''}${isAcked ? ' is-acked' : ''}${expanded ? ' expanded' : ''}`}
        onClick={() => handleSelectAndJump(entry, acked)}
      >
        {entry.ackable ? (
          <button
            type="button"
            className={`thread-answers-gutter${acked ? ' acked' : ''}`}
            aria-label={acked ? 'Mark answer unacknowledged' : 'Acknowledge answer'}
            title={acked ? 'Acknowledged (click to un-ack)' : 'Click to acknowledge'}
            onClick={(event) => {
              event.stopPropagation();
              handleToggleAck(entry, acked);
            }}
          >
            {acked ? <CheckIcon /> : <span className="thread-answers-dot" aria-hidden="true" />}
          </button>
        ) : entry.kind === 'agent-question' ? (
          <span
            className={`thread-answers-gutter${entry.pending ? ' pending-q' : ' acked'}`}
            aria-hidden="true"
          >
            <QuestionIcon />
          </span>
        ) : (
          <span className="thread-answers-gutter" aria-hidden="true">
            <ClockIcon />
          </span>
        )}

        <div className="thread-answers-main">
          {questionsMode ? (
            <>
              <div className="thread-answers-top-line">
                <span className={`thread-answers-tag ${tag.className}`}>
                  {entry.kind === 'answer' ? 'Answered Q' : tag.label}
                </span>
                {age && <span className="thread-answers-time">{age}</span>}
              </div>
              <div className="thread-answers-excerpt question-lead">
                {entry.question || 'Question'}
              </div>
              {entry.answer && (
                <div className="thread-answers-q-line" title={excerptPlainText(entry.answer)}>
                  <span className="thread-answers-q-prefix">A</span>
                  <span className="thread-answers-q-text">{excerptPlainText(entry.answer)}</span>
                </div>
              )}
            </>
          ) : (
            <>
              <div className="thread-answers-top-line">
                <div
                  className="thread-answers-q-line"
                  title={entry.question || 'Proactive notify_user update'}
                >
                  {entry.question ? (
                    <>
                      <span className="thread-answers-q-prefix">
                        {entry.kind === 'agent-question' ? '?' : 'Q'}
                      </span>
                      <span className="thread-answers-q-text">{entry.question}</span>
                    </>
                  ) : (
                    <span className="thread-answers-q-text proactive">
                      Proactive notify_user update
                    </span>
                  )}
                </div>
                {age && <span className="thread-answers-time">{age}</span>}
              </div>
              {entry.answer ? (
                expanded ? (
                  <div
                    className="thread-answers-markdown markdown"
                    onClick={(event) => {
                      if ((event.target as Element).closest('a, button')) event.stopPropagation();
                    }}
                  >
                    <Markdown
                      text={entry.answer}
                      cwd={thread.cwd}
                      threadId={thread.id}
                      openDocument={openDocument}
                    />
                  </div>
                ) : (
                  <div className="thread-answers-excerpt">{excerptPlainText(entry.answer)}</div>
                )
              ) : (
                <div className="thread-answers-excerpt placeholder">
                  Waiting for the agent’s answer…
                </div>
              )}
            </>
          )}

          <div className="thread-answers-foot">
            <div className="thread-answers-badges">
              {!questionsMode && (
                <span className={`thread-answers-tag ${tag.className}`}>{tag.label}</span>
              )}
              {expandable && (
                <button
                  type="button"
                  className="thread-answers-expand"
                  aria-expanded={expanded}
                  onClick={(event) => {
                    event.stopPropagation();
                    setExpandedIds((prev) => ({ ...prev, [entry.id]: !prev[entry.id] }));
                  }}
                >
                  {expanded ? 'Less' : 'More'}
                </button>
              )}
            </div>
            <div className="thread-answers-row-acts">
              {entry.ackable && (
                <button
                  type="button"
                  className={`thread-answers-ack-btn${acked ? ' acked' : ''}`}
                  aria-pressed={acked}
                  title={acked ? 'Click to un-ack' : 'Acknowledge this answer'}
                  onClick={(event) => {
                    event.stopPropagation();
                    handleToggleAck(entry, acked);
                  }}
                >
                  <CheckIcon />
                  <span>{acked ? 'Acked' : 'Ack'}</span>
                </button>
              )}
              <button
                type="button"
                className="thread-answers-mini"
                aria-label="Jump to message in chat"
                title="Scroll chat to this item"
                onClick={(event) => {
                  event.stopPropagation();
                  handleSelectAndJump(entry, acked);
                }}
              >
                <JumpIcon />
              </button>
            </div>
          </div>
        </div>
      </div>
    );
  };

  if (state.loading && !data) {
    return (
      <div className="thread-answers-pane" aria-label="Thread answers">
        <div className="thread-answers-empty">
          <p className="thread-answers-empty-sub" role="status">
            Loading answers…
          </p>
        </div>
      </div>
    );
  }

  if (state.failed && !data) {
    return (
      <div className="thread-answers-pane" aria-label="Thread answers">
        <div className="thread-answers-empty">
          <p className="thread-answers-empty-sub" role="status">
            Answers for this thread could not be loaded.
          </p>
          <button
            type="button"
            className="thread-answers-more"
            onClick={() => refreshThreadAnswers(thread.id)}
          >
            Retry
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="thread-answers-pane" aria-label="Thread answers">
      <div className="thread-answers-toolbar">
        <div className="thread-answers-segs" role="group" aria-label="Filter answers">
          <button
            type="button"
            className={`thread-answers-seg${filter === 'all' ? ' active' : ''}`}
            aria-pressed={filter === 'all'}
            onClick={() => switchFilter('all')}
          >
            <span>All</span>
            <span className="thread-answers-seg-count">{resolvedEntries.length}</span>
          </button>
          <button
            type="button"
            className={`thread-answers-seg${filter === 'unacked' ? ' active' : ''}`}
            aria-pressed={filter === 'unacked'}
            onClick={() => switchFilter('unacked')}
          >
            {unackedCount > 0 && <span className="thread-answers-seg-dot" aria-hidden="true" />}
            <span>Unacked</span>
            <span className="thread-answers-seg-count">{unackedLabel}</span>
          </button>
          <button
            type="button"
            className={`thread-answers-seg${filter === 'questions' ? ' active' : ''}`}
            aria-pressed={filter === 'questions'}
            onClick={() => switchFilter('questions')}
          >
            <span>Questions</span>
            <span className="thread-answers-seg-count">{questionsCount}</span>
          </button>
        </div>

        <div className="thread-answers-toolbar-right">
          <button
            type="button"
            className={`thread-answers-tool-btn${autoAckOnJump ? ' active' : ''}`}
            aria-pressed={autoAckOnJump}
            title="Automatically acknowledge an answer when clicking it to jump in chat"
            onClick={() => autoAckAnswersOnJump.set(autoAckOnJump ? 'off' : 'on')}
          >
            <span className="thread-answers-auto-dot" aria-hidden="true" />
            <span>Auto-ack</span>
          </button>

          {hasIncompleteAckAll ? (
            <>
              <button
                type="button"
                className="thread-answers-tool-btn ack-all resume"
                title="Continue acknowledging older answers in this thread"
                onClick={handleAckAll}
              >
                <DoubleCheckIcon />
                <span>Retry Ack all</span>
              </button>
              {undoAckAllIds && undoAckAllIds.length > 0 && (
                <button
                  type="button"
                  className="thread-answers-tool-btn undo"
                  onClick={handleUndoAckAll}
                >
                  <UndoIcon />
                  <span>Undo</span>
                </button>
              )}
            </>
          ) : undoAckAllIds ? (
            <button
              type="button"
              className="thread-answers-tool-btn undo"
              onClick={handleUndoAckAll}
            >
              <UndoIcon />
              <span>Undo</span>
            </button>
          ) : (
            <button
              type="button"
              className="thread-answers-tool-btn ack-all"
              disabled={unackedCount === 0}
              title="Acknowledge all unacknowledged answers in this thread"
              onClick={handleAckAll}
            >
              <DoubleCheckIcon />
              <span>Ack all</span>
            </button>
          )}
        </div>
      </div>

      {hasIncompleteAckAll && (
        <div className="thread-answers-notice" role="status">
          Ack all paused before reaching older pages — retry to finish.
        </div>
      )}

      {displayEntries.length === 0 ? (
        <div className="thread-answers-empty">
          {filter === 'unacked' && unackedCount > 0 && data?.hasMore ? (
            <>
              <p className="thread-answers-empty-title">Unacknowledged answers on older pages</p>
              <p className="thread-answers-empty-sub">
                {unackedLabel} unacknowledged {unackedCount === 1 ? 'answer is' : 'answers are'}{' '}
                earlier in this thread.
              </p>
              <button
                type="button"
                className="thread-answers-more"
                disabled={state.loadingMore}
                onClick={() =>
                  refreshThreadAnswers(thread.id, {
                    beforeSeq: data.nextBeforeSeq,
                    append: true,
                  })
                }
              >
                {state.loadingMore ? 'Loading…' : 'Load older answers'}
              </button>
            </>
          ) : filter === 'unacked' && countsPartial && data?.hasMore ? (
            <>
              <p className="thread-answers-empty-title">Loaded answers acknowledged</p>
              <p className="thread-answers-empty-sub">
                Older pages from this host have not been scanned yet.
              </p>
              <button
                type="button"
                className="thread-answers-more"
                disabled={state.loadingMore}
                onClick={() =>
                  refreshThreadAnswers(thread.id, {
                    beforeSeq: data.nextBeforeSeq,
                    append: true,
                  })
                }
              >
                {state.loadingMore ? 'Loading…' : 'Load older answers'}
              </button>
            </>
          ) : filter === 'unacked' && unackedCount === 0 && resolvedEntries.length > 0 ? (
            <>
              <span className="thread-answers-empty-ico" aria-hidden="true">
                <CheckIcon />
              </span>
              <p className="thread-answers-empty-title">All caught up</p>
              <p className="thread-answers-empty-sub">
                Every answer in this thread has been acknowledged.
              </p>
              <button
                type="button"
                className="thread-answers-empty-link"
                onClick={() => switchFilter('all')}
              >
                Show all items
              </button>
            </>
          ) : filter === 'unacked' && unackedCount > 0 ? (
            <>
              <p className="thread-answers-empty-title">Unacknowledged answers out of view</p>
              <p className="thread-answers-empty-sub">
                Refresh to load the {unackedCount} unacknowledged{' '}
                {unackedCount === 1 ? 'answer' : 'answers'}.
              </p>
              <button
                type="button"
                className="thread-answers-more"
                onClick={() => refreshThreadAnswers(thread.id)}
              >
                Refresh
              </button>
            </>
          ) : filter === 'questions' && data?.hasMore && data.nextBeforeSeq !== undefined ? (
            <>
              <p className="thread-answers-empty-title">No questions on loaded pages</p>
              <p className="thread-answers-empty-sub">
                Older pages in this thread have not been loaded yet.
              </p>
              <button
                type="button"
                className="thread-answers-more"
                disabled={state.loadingMore}
                onClick={() =>
                  refreshThreadAnswers(thread.id, {
                    beforeSeq: data.nextBeforeSeq,
                    append: true,
                  })
                }
              >
                {state.loadingMore ? 'Loading…' : 'Load older answers'}
              </button>
            </>
          ) : (
            <>
              <p className="thread-answers-empty-title">
                {filter === 'questions' ? 'No questions yet' : 'No answers yet'}
              </p>
              <p className="thread-answers-empty-sub">
                Final replies, notify_user answers, and questions in this thread appear here.
              </p>
              {data?.hasMore && data.nextBeforeSeq !== undefined && (
                <button
                  type="button"
                  className="thread-answers-more"
                  disabled={state.loadingMore}
                  onClick={() =>
                    refreshThreadAnswers(thread.id, {
                      beforeSeq: data.nextBeforeSeq,
                      append: true,
                    })
                  }
                >
                  {state.loadingMore ? 'Loading…' : 'Load older answers'}
                </button>
              )}
            </>
          )}
        </div>
      ) : (
        <div
          ref={listRef}
          className="thread-answers-list"
          role="listbox"
          aria-label={filter === 'questions' ? 'Thread questions' : 'Thread answers'}
          onKeyDown={handleListKeyDown}
        >
          {filter === 'questions' ? (
            <>
              {openQuestions.length > 0 && (
                <>
                  <h3 className="thread-answers-group-head">
                    <span>Open / awaiting reply</span>
                    <span className="thread-answers-group-count">{openQuestions.length}</span>
                  </h3>
                  {openQuestions.map(({ entry, acked }) => renderRow(entry, acked, true))}
                </>
              )}
              {answeredQuestions.length > 0 && (
                <>
                  <h3 className="thread-answers-group-head">
                    <span>Answered questions</span>
                    <span className="thread-answers-group-count">{answeredQuestions.length}</span>
                  </h3>
                  {answeredQuestions.map(({ entry, acked }) => renderRow(entry, acked, true))}
                </>
              )}
            </>
          ) : (
            displayEntries.map(({ entry, acked }) => renderRow(entry, acked, false))
          )}
        </div>
      )}

      {displayEntries.length > 0 && data?.hasMore && data.nextBeforeSeq !== undefined && (
        <button
          type="button"
          className="thread-answers-more"
          disabled={state.loadingMore}
          onClick={() =>
            refreshThreadAnswers(thread.id, {
              beforeSeq: data.nextBeforeSeq,
              append: true,
            })
          }
        >
          {state.loadingMore ? 'Loading older…' : 'Show older…'}
        </button>
      )}
    </div>
  );
}
