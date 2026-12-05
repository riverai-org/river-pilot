import { invoke } from '@tauri-apps/api/core';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from 'react';
import { createPortal } from 'react-dom';
import {
  showInlineTabStatus,
  suggestMyNextMessage,
  useDraftSuggestionDebug,
} from './draftSuggestion';
import { onBackdropClick, useEscape } from './hooks';
import type { Thread } from './types';

const FOCUSABLE =
  'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), a[href], [tabindex]:not([tabindex="-1"])';

export interface PreviewStateFlags {
  hasUnbuiltPlan: boolean;
  skippedDecision: boolean;
  requestHasImages: boolean;
  requestHasAttachments: boolean;
  backgroundWork?: boolean;
}

export interface PreviewDiagnostic {
  threadId: string;
  replySeq?: number;
  phase:
    | 'idle'
    | 'generating'
    | 'ready'
    | 'abstained'
    | 'ineligible'
    | 'timeout'
    | 'error'
    | 'invalid_output';
  reason?: string;
  detail?: string;
  trigger: 'prefetch' | 'on_demand' | 'manual';
  cacheHit: boolean;
  model?: string;
  provider?: string;
  startedAt: string;
  completedAt?: string;
  latencyMs?: number;
  stateFlags?: PreviewStateFlags;
  previewText?: string;
  updatedSeq: number;
}

export interface NextMessageDebugSnapshot {
  host: string;
  configuredModel: string;
  cacheCount: number;
  cacheLimit: number;
  prefetchEnabled?: boolean;
  prefetchInFlight: number;
  prefetchLimit: number;
  thread?: PreviewDiagnostic | null;
  recent: PreviewDiagnostic[];
}

function formatFlags(flags?: PreviewStateFlags): string {
  if (!flags) return '—';
  const active = [
    flags.hasUnbuiltPlan && 'hasUnbuiltPlan',
    flags.skippedDecision && 'skippedDecision',
    flags.requestHasImages && 'requestHasImages',
    flags.requestHasAttachments && 'requestHasAttachments',
    flags.backgroundWork && 'backgroundWork',
  ].filter(Boolean);
  return active.length ? active.join(', ') : 'none';
}

function formatLatency(diag?: PreviewDiagnostic | null, now?: number): string {
  if (!diag) return '—';
  if (diag.latencyMs !== undefined) return `${diag.latencyMs} ms`;
  if (diag.phase === 'generating' && now !== undefined) {
    const started = Date.parse(diag.startedAt);
    if (!Number.isNaN(started)) return `${Math.max(0, now - started)} ms…`;
  }
  return '—';
}

/**
 * Dev-only Next-Message Suggestions Debug Inspector.
 * Displays live frontend and owning-host eligibility, cache, prefetch, and generation status.
 */
export function DebugPanel({
  thread,
  threads,
  close,
}: {
  thread: Thread | undefined;
  threads: readonly Thread[];
  close(): void;
}) {
  useEscape(true, close);
  const [snapshot, setSnapshot] = useState<NextMessageDebugSnapshot | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const threadId = thread?.id ?? null;
  const clientDebug = useDraftSuggestionDebug(thread?.id);
  const suggestEnabled = suggestMyNextMessage.use() === 'on';
  const inlineStatus = showInlineTabStatus.use() === 'on';

  const dialogRef = useRef<HTMLDivElement>(null);
  const requestSeq = useRef(0);
  const refreshSeq = useRef(0);
  const refreshInFlight = useRef(false);
  const titles = useMemo(() => new Map(threads.map((t) => [t.id, t.title || t.id])), [threads]);

  // Move focus into the modal on open and restore the previous element on close.
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const dialog = dialogRef.current;
    if (dialog) {
      const first = dialog.querySelector<HTMLElement>(FOCUSABLE);
      (first ?? dialog).focus({ preventScroll: true });
    }
    return () => {
      if (previous?.isConnected) previous.focus({ preventScroll: true });
    };
  }, []);

  const onDialogKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Tab') {
      const dialog = dialogRef.current;
      if (!dialog) return;
      const focusables = [...dialog.querySelectorAll<HTMLElement>(FOCUSABLE)];
      if (!focusables.length) {
        event.preventDefault();
        dialog.focus({ preventScroll: true });
      } else {
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        const active = document.activeElement as HTMLElement | null;
        if (event.shiftKey) {
          if (!active || active === first || !dialog.contains(active)) {
            event.preventDefault();
            last.focus();
          }
        } else if (!active || active === last || !dialog.contains(active)) {
          event.preventDefault();
          first.focus();
        }
      }
    }
    if (event.key !== 'Escape') event.stopPropagation();
  };

  const applyResult = useCallback((seq: number, result: NextMessageDebugSnapshot | null) => {
    if (seq !== requestSeq.current) return;
    if (!result) {
      setSnapshot(null);
      setUnavailable(true);
    } else {
      setUnavailable(false);
      setSnapshot(result);
    }
  }, []);

  const refreshNow = async () => {
    const seq = (requestSeq.current += 1);
    const myRefresh = (refreshSeq.current += 1);
    refreshInFlight.current = true;
    setRefreshing(true);
    try {
      const result = await invoke<NextMessageDebugSnapshot | null>('next_message_debug', {
        threadId,
        refresh: true,
      });
      applyResult(seq, result);
    } catch (error: unknown) {
      // No thread is behind the inspector's own reads: the debug log.
      console.debug('next_message_debug', error);
      if (seq === requestSeq.current) {
        setSnapshot(null);
        setUnavailable(true);
      }
    } finally {
      if (myRefresh === refreshSeq.current) {
        refreshInFlight.current = false;
        setRefreshing(false);
      }
    }
  };

  useEffect(() => {
    let active = true;
    let timer: number | undefined;
    const schedule = () => {
      if (!active) return;
      timer = window.setTimeout(() => {
        if (!active) return;
        setNow(Date.now());
        poll();
      }, 1_500);
    };
    const poll = () => {
      if (refreshInFlight.current) {
        schedule();
        return;
      }
      const seq = (requestSeq.current += 1);
      void invoke<NextMessageDebugSnapshot | null>('next_message_debug', {
        threadId,
        refresh: false,
      })
        .then(
          (result) => {
            if (active) applyResult(seq, result);
          },
          (error: unknown) => {
            console.debug('next_message_debug', error);
            if (active && seq === requestSeq.current) {
              setSnapshot(null);
              setUnavailable(true);
            }
          },
        )
        .finally(schedule);
    };
    poll();
    return () => {
      active = false;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [threadId, applyResult]);

  const hostThread =
    snapshot?.thread && snapshot.thread.threadId === threadId ? snapshot.thread : null;

  return createPortal(
    <div className="modal-backdrop" role="presentation" onMouseDown={onBackdropClick(close)}>
      <div
        ref={dialogRef}
        tabIndex={-1}
        className="modal debug-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="debug-panel-title"
        onKeyDown={onDialogKeyDown}
      >
        <header className="debug-panel-header">
          <div className="debug-panel-heading">
            <h2 id="debug-panel-title">Debug: Next-Message Suggestions</h2>
            <p className="muted">
              Dev-only live status for daemon idle prefetch and composer Tab completion.
            </p>
          </div>
          <div className="debug-panel-actions">
            <button
              type="button"
              disabled={refreshing || !thread}
              onClick={() => void refreshNow()}
            >
              {refreshing ? 'Refreshing…' : 'Regenerate now'}
            </button>
          </div>
          <button type="button" aria-label="Close Debug Inspector" onClick={close}>
            ×
          </button>
        </header>

        <div className="debug-panel-body">
          <div className="debug-panel-controls">
            <label className="debug-toggle">
              <input
                type="checkbox"
                checked={inlineStatus}
                onChange={(event) => showInlineTabStatus.set(event.target.checked ? 'on' : 'off')}
              />
              Show inline Tab status pill in composer
            </label>
            <span className="muted">
              Desktop toggle: <strong>{suggestEnabled ? 'On' : 'Off'}</strong>
              {snapshot && (
                <>
                  {' · '}Model: <strong>{snapshot.configuredModel || '(unset)'}</strong>
                  {' · '}Cache:{' '}
                  <strong>
                    {snapshot.cacheCount}/{snapshot.cacheLimit}
                  </strong>
                  {' · '}Prefetch:{' '}
                  <strong>
                    {snapshot.prefetchInFlight}/{snapshot.prefetchLimit}
                  </strong>
                </>
              )}
            </span>
          </div>

          {unavailable && (
            <p className="muted" role="status">
              Debug snapshot unavailable on this daemon (older daemon or release build).
            </p>
          )}

          {thread && (
            <section className="debug-section" aria-label="Current thread status">
              <h3>Current thread: {thread.title || thread.id}</h3>
              <div className="debug-grid">
                <div className="debug-card">
                  <h4>Frontend composer gate</h4>
                  {clientDebug ? (
                    <dl className="debug-dl">
                      <dt>Phase</dt>
                      <dd>
                        <span className={`debug-badge phase-${clientDebug.phase}`}>
                          {clientDebug.phase}
                        </span>
                      </dd>
                      <dt>Reason</dt>
                      <dd>{clientDebug.reason ?? '—'}</dd>
                      <dt>Draft state</dt>
                      <dd>{clientDebug.draftState}</dd>
                      <dt>Reply seq</dt>
                      <dd>{clientDebug.replySeq ?? '—'}</dd>
                      <dt>Latency</dt>
                      <dd>
                        {clientDebug.latencyMs !== undefined ? `${clientDebug.latencyMs} ms` : '—'}
                      </dd>
                    </dl>
                  ) : (
                    <p className="muted">No frontend state recorded for this thread yet.</p>
                  )}
                </div>

                <div className="debug-card">
                  <h4>Owning daemon status</h4>
                  {hostThread ? (
                    <dl className="debug-dl">
                      <dt>Phase</dt>
                      <dd>
                        <span className={`debug-badge phase-${hostThread.phase}`}>
                          {hostThread.phase}
                        </span>
                        {hostThread.cacheHit && <span className="debug-badge">cache hit</span>}
                      </dd>
                      <dt>Trigger</dt>
                      <dd>{hostThread.trigger}</dd>
                      <dt>Reason</dt>
                      <dd>{hostThread.reason ?? '—'}</dd>
                      {hostThread.detail && (
                        <>
                          <dt>Detail</dt>
                          <dd>{hostThread.detail}</dd>
                        </>
                      )}
                      <dt>Model / Provider</dt>
                      <dd>
                        {hostThread.model ?? '—'}
                        {hostThread.provider ? ` (${hostThread.provider})` : ''}
                      </dd>
                      <dt>Latency</dt>
                      <dd>{formatLatency(hostThread, now)}</dd>
                      <dt>Flags</dt>
                      <dd>{formatFlags(hostThread.stateFlags)}</dd>
                    </dl>
                  ) : (
                    <p className="muted">Waiting for host snapshot…</p>
                  )}
                </div>
              </div>
              {(hostThread?.previewText || clientDebug?.previewText) && (
                <div className="debug-preview-box">
                  <span className="muted">Suggestion: </span>
                  <code>{hostThread?.previewText ?? clientDebug?.previewText}</code>
                </div>
              )}
            </section>
          )}

          {snapshot && (
            <section className="debug-section" aria-label="Recent host generations">
              <h3>Recent generations ({snapshot.recent.length})</h3>
              {snapshot.recent.length === 0 ? (
                <p className="muted">No next-message generations recorded on this host yet.</p>
              ) : (
                <div className="debug-table-wrap">
                  <table className="debug-table">
                    <thead>
                      <tr>
                        <th>Thread</th>
                        <th>Phase</th>
                        <th>Trigger</th>
                        <th>Latency</th>
                        <th>Model</th>
                        <th>Reason / Preview</th>
                      </tr>
                    </thead>
                    <tbody>
                      {snapshot.recent.map((item) => (
                        <tr
                          key={`${item.threadId}:${item.updatedSeq}`}
                          className={item.threadId === thread?.id ? 'current' : undefined}
                        >
                          <td title={item.threadId}>
                            {titles.get(item.threadId) ?? item.threadId}
                          </td>
                          <td>
                            <span className={`debug-badge phase-${item.phase}`}>{item.phase}</span>
                            {item.cacheHit && <span className="debug-badge">cached</span>}
                          </td>
                          <td>{item.trigger}</td>
                          <td>{formatLatency(item, now)}</td>
                          <td>{item.model ?? '—'}</td>
                          <td className="debug-preview-cell">
                            {item.previewText
                              ? item.previewText
                              : item.reason
                                ? `${item.reason}${item.detail ? `: ${item.detail}` : ''}`
                                : '—'}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </section>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
