import { memo, useEffect, useState } from 'react';
import type { RetryState } from './types';

export const RetryStatus = memo(function RetryStatus({ retry }: { retry: RetryState }) {
  const deadline = Date.parse(retry.retryAt);
  const [clock, setClock] = useState(() => ({ retryAt: retry.retryAt, now: Date.now() }));
  if (clock.retryAt !== retry.retryAt) setClock({ retryAt: retry.retryAt, now: Date.now() });
  const seconds = Math.max(0, Math.ceil((deadline - clock.now) / 1000));
  useEffect(() => {
    if (deadline <= Date.now()) return;
    const timer = window.setInterval(() => {
      const current = Date.now();
      setClock({ retryAt: retry.retryAt, now: current });
      if (current >= deadline) window.clearInterval(timer);
    }, 250);
    return () => window.clearInterval(timer);
  }, [deadline, retry.retryAt]);
  const unreachable = clockTime(retry.unreachableSince);
  const limited = clockTime(retry.rateLimitedSince);
  const provider = retry.provider?.trim();
  const busy = !!limited && !!provider;
  const hint = unreachable ? ' · Stop to cancel or switch models' : '';
  const countdown = unreachable
    ? seconds > 0
      ? ` in ${seconds}s`
      : '…'
    : busy
      ? seconds > 0
        ? ` in ${seconds}s`
        : '…'
      : seconds > 0
        ? ` · in ${seconds}s`
        : '…';
  const attempt = unreachable
    ? `Model service unavailable since ${unreachable} · retrying`
    : busy
      ? retry.busyScope === 'service'
        ? `${provider} is busy, retrying`
        : `${provider} is busy for this account, retrying`
      : limited
        ? `Rate limited since ${limited} · retrying · attempt ${retry.attempt}`
        : `Retrying · attempt ${retry.attempt} of ${retry.maxAttempts}`;
  return (
    <div
      className="trace activity-line retry-status"
      role="status"
      aria-label={attempt + hint}
      title={retry.reason}
    >
      <span className="shimmer" aria-hidden="true">
        {attempt}
        {countdown}
        {hint}
      </span>
    </div>
  );
});

function clockTime(at?: string) {
  const ms = at ? Date.parse(at) : NaN;
  return Number.isFinite(ms)
    ? new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })
    : undefined;
}
