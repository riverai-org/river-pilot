import { memo, useContext, useState } from 'react';
import { Actions } from './hooks';
import { alertSummary } from './threadAlerts';
import type { Item } from './types';

/**
 * Surfaces undismissed `system` alerts that are not already visible as the
 * bottom item of the transcript (for example, alerts buried earlier in a
 * long-running thread or outside the latest 100-item page).
 */
export const ThreadAlertBanner = memo(function ThreadAlertBanner({
  alerts,
  onJump,
  fail,
}: {
  alerts: readonly Item[];
  /** Scrolls to and highlights a transcript alert item by ID. */
  onJump?(id: string): void;
  fail(error: unknown): void;
}) {
  const actions = useContext(Actions);
  const [pendingIds, setPendingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [dismissingAll, setDismissingAll] = useState(false);

  if (alerts.length === 0) return null;

  const dismissOne = async (alert: Item) => {
    if (pendingIds.has(alert.id)) return;
    setPendingIds((current) => {
      const next = new Set(current);
      next.add(alert.id);
      return next;
    });
    try {
      await actions.act({
        action: 'dismiss_alert',
        id: alert.threadId,
        item: alert.id,
      });
    } catch (error) {
      setPendingIds((current) => {
        if (!current.has(alert.id)) return current;
        const next = new Set(current);
        next.delete(alert.id);
        return next;
      });
      fail(error);
    }
  };

  const dismissAll = async () => {
    const targets = alerts.filter((alert) => !pendingIds.has(alert.id));
    if (!targets.length || dismissingAll) return;
    setDismissingAll(true);
    setPendingIds((current) => {
      const next = new Set(current);
      for (const alert of targets) next.add(alert.id);
      return next;
    });
    try {
      const results = await Promise.allSettled(
        targets.map((alert) =>
          actions.act({
            action: 'dismiss_alert',
            id: alert.threadId,
            item: alert.id,
          }),
        ),
      );
      const failed: string[] = [];
      results.forEach((result, index) => {
        if (result.status === 'rejected') {
          failed.push(targets[index].id);
          fail(result.reason);
        }
      });
      if (failed.length) {
        setPendingIds((current) => {
          const next = new Set(current);
          for (const id of failed) next.delete(id);
          return next;
        });
      }
    } finally {
      setDismissingAll(false);
    }
  };

  const diamond = (
    <svg className="thread-notice-icon thread-alert-icon" viewBox="0 0 16 16" aria-hidden="true">
      <path d="M8 2.2 13.8 8 8 13.8 2.2 8Z" />
    </svg>
  );

  // Single alert: compact one-row strip matching `ThreadNotice`.
  if (alerts.length === 1) {
    const alert = alerts[0];
    const summary = alertSummary(alert.text);
    const pending = pendingIds.has(alert.id);
    return (
      <div className="thread-notice-slot">
        <section
          className="thread-notice thread-alert-banner"
          aria-label="Undismissed alert"
          data-kind="alert"
          data-alert-id={alert.id}
        >
          {diamond}
          <p className="thread-notice-text" title={alert.text || summary}>
            <strong>Alert:</strong>
            <span> {summary}</span>
          </p>
          <div className="thread-alert-actions">
            {onJump && (
              <button
                type="button"
                className="thread-alert-jump"
                onClick={() => {
                  onJump(alert.id);
                }}
              >
                Jump to message
              </button>
            )}
            <button
              type="button"
              className="thread-alert-dismiss"
              aria-label={`Dismiss alert: ${summary}`}
              disabled={pending}
              aria-busy={pending}
              onClick={() => {
                void dismissOne(alert);
              }}
            >
              {pending ? 'Dismissing…' : 'Dismiss'}
            </button>
          </div>
        </section>
      </div>
    );
  }

  // Multiple alerts: header with Dismiss all plus individual Jump / Dismiss rows.
  const allPending = alerts.every((alert) => pendingIds.has(alert.id));
  return (
    <div className="thread-notice-slot">
      <section
        className="thread-notice thread-alert-banner thread-alert-banner-multi"
        aria-label={`${alerts.length} undismissed alerts`}
        data-kind="alert"
      >
        <div className="thread-alert-head">
          {diamond}
          <strong>{alerts.length} undismissed alerts</strong>
          <button
            type="button"
            className="thread-alert-dismiss-all"
            disabled={dismissingAll || allPending}
            aria-busy={dismissingAll || allPending}
            onClick={() => {
              void dismissAll();
            }}
          >
            {dismissingAll || allPending ? 'Dismissing…' : 'Dismiss all'}
          </button>
        </div>
        <ul className="thread-alert-list">
          {alerts.map((alert) => {
            const summary = alertSummary(alert.text);
            const pending = pendingIds.has(alert.id);
            return (
              <li key={alert.id} className="thread-alert-row" data-alert-id={alert.id}>
                <span className="thread-alert-row-text" title={alert.text || summary}>
                  {summary}
                </span>
                <div className="thread-alert-actions">
                  {onJump && (
                    <button
                      type="button"
                      className="thread-alert-jump"
                      onClick={() => {
                        onJump(alert.id);
                      }}
                    >
                      Jump to message
                    </button>
                  )}
                  <button
                    type="button"
                    className="thread-alert-dismiss"
                    aria-label={`Dismiss alert: ${summary}`}
                    disabled={pending}
                    aria-busy={pending}
                    onClick={() => {
                      void dismissOne(alert);
                    }}
                  >
                    {pending ? 'Dismissing…' : 'Dismiss'}
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      </section>
    </div>
  );
});
