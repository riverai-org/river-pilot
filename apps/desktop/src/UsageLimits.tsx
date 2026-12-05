import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ContextMenu } from './ContextMenu';
import { useDismiss } from './hooks';
import {
  clampPercent,
  formatLimitReset,
  limitTone,
  overallLimitTone,
  refreshProviderLimits,
  selectPrimaryLimits,
  shortWindowLabel,
  useProviderLimits,
  windowHeading,
} from './providerLimits';
import type { ProviderLimitWindow, ProviderLimits } from './types';

const CLOCK_TICK_MS = 30_000;

/** Shared click handler so every Refresh button counts under one telemetry name. */
function runRefreshLimits(onStart?: () => void, onDone?: () => void) {
  onStart?.();
  void refreshProviderLimits().finally(() => onDone?.());
}

/**
 * Live wall clock: ticks every 30s while active and exposes an imperative
 * `refresh` callback for event handlers (opening, hovering, focusing).
 */
function useLimitClock(active: boolean): [number, () => void] {
  const [now, setNow] = useState(() => Date.now());
  const refresh = useCallback(() => setNow(Date.now()), []);
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNow(Date.now()), CLOCK_TICK_MS);
    return () => clearInterval(timer);
  }, [active]);
  return [now, refresh];
}

/** One usage limit window row: heading, remaining percentage, progress bar, and reset caption. */
export function LimitMeterRow({ window, now }: { window: ProviderLimitWindow; now: number }) {
  const remaining = clampPercent(window.remainingPercent);
  const tone = limitTone(remaining);
  const heading = windowHeading(window);
  const resetText = formatLimitReset(window.resetsAt, now);
  return (
    <div className="limit-meter" data-window={window.id} data-tone={tone}>
      <div className="limit-meter-head">
        <span className="limit-meter-label">{heading}</span>
        <span className="limit-meter-value" data-tone={tone}>
          {tone === 'exhausted' ? (
            <>
              <span className="limit-meter-badge">Limit reached</span>
              <span>0% left</span>
            </>
          ) : (
            `${remaining}% left`
          )}
        </span>
      </div>
      <div
        className="limit-meter-track"
        role="progressbar"
        aria-label={heading}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={remaining}
        aria-valuetext={resetText ? `${remaining}% left, ${resetText}` : `${remaining}% left`}
      >
        <span className="limit-meter-fill" data-tone={tone} style={{ width: `${remaining}%` }} />
      </div>
      {resetText && <div className="limit-meter-reset">{resetText}</div>}
    </div>
  );
}

/**
 * Compact inline summary shown inside a collapsed Settings → Providers row
 * when an account has active usage limits (e.g. "5h 72% · 7d 84%").
 */
export function ProviderLimitsInline({ limits }: { limits: ProviderLimits }) {
  if (!limits.windows.length) return null;
  const tone = overallLimitTone(limits.windows);
  const summary = limits.windows
    .map((window) => `${shortWindowLabel(window)} ${clampPercent(window.remainingPercent)}%`)
    .join(' · ');
  return (
    <span
      className="provider-limits-inline"
      data-tone={tone}
      title={limits.windows
        .map((window) => `${windowHeading(window)}: ${clampPercent(window.remainingPercent)}% left`)
        .join(' · ')}
    >
      <span className="provider-limits-inline-dot" aria-hidden="true" />
      <span>{summary}</span>
    </span>
  );
}

/**
 * Detailed usage limits card shown inside an expanded Settings → Providers row.
 * Displays only remaining percentages and reset times — never dollar amounts.
 */
export function ProviderLimitsCard({
  limits,
  nowOverride,
}: {
  limits: ProviderLimits;
  /** Deterministic timestamp override for tests and visual previews. */
  nowOverride?: number;
}) {
  const [liveNow] = useLimitClock(nowOverride === undefined);
  const now = nowOverride ?? liveNow;
  const [refreshing, setRefreshing] = useState(false);
  if (!limits.windows.length) return null;
  const tone = overallLimitTone(limits.windows);
  return (
    <section
      className="provider-limits-card"
      aria-label={`${limits.name} usage limits`}
      data-tone={tone}
    >
      <div className="provider-limits-card-head">
        <span className="provider-limits-card-title">Usage limits</span>
        <button
          type="button"
          className="provider-limits-refresh"
          disabled={refreshing}
          onClick={() =>
            runRefreshLimits(
              () => setRefreshing(true),
              () => setRefreshing(false),
            )
          }
        >
          {refreshing ? 'Refreshing…' : 'Refresh'}
        </button>
      </div>
      <div className="provider-limits-list">
        {limits.windows.map((window) => (
          <LimitMeterRow key={window.id} window={window} now={now} />
        ))}
      </div>
    </section>
  );
}

/**
 * Status-bar usage limits indicator (`usage_limits` widget) and anchored popover.
 * Hidden completely when no signed-in provider reports active usage limit windows.
 */
export function StatusLimitsWidget({
  activeAccount,
  openEndpoints,
  limitsOverride,
  defaultOpen = false,
  nowOverride,
}: {
  /** Signed-in account backing the active thread's model route, if any. */
  activeAccount?: string | null;
  openEndpoints(): void;
  /** Optional deterministic limits override for tests and visual previews. */
  limitsOverride?: ProviderLimits[];
  /** Opens the popover immediately when mounted (used for visual previews/tests). */
  defaultOpen?: boolean;
  /** Deterministic timestamp override for tests and visual previews. */
  nowOverride?: number;
}) {
  const subscribed = useProviderLimits();
  const entries = limitsOverride ?? subscribed;
  const primary = useMemo(
    () => selectPrimaryLimits(entries, activeAccount),
    [entries, activeAccount],
  );
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const inside = useMemo(() => [button, popover], []);
  const refocus = useRef(false);
  const hasLimits = !!primary && !!entries?.length;
  const [prevHasLimits, setPrevHasLimits] = useState(hasLimits);
  if (prevHasLimits !== hasLimits) {
    setPrevHasLimits(hasLimits);
    if (!hasLimits && anchor) setAnchor(null);
  }
  const open = !!anchor && hasLimits;
  const close = useCallback(() => {
    refocus.current = !!popover.current?.contains(document.activeElement);
    setAnchor(null);
  }, []);
  useDismiss(open, inside, close);
  const [liveNow, refreshNow] = useLimitClock(open && nowOverride === undefined);
  const now = nowOverride ?? liveNow;

  useEffect(() => {
    if (!defaultOpen || !hasLimits || anchor) return;
    const rect = button.current?.getBoundingClientRect();
    if (rect) setAnchor(rect);
  }, [defaultOpen, hasLimits, anchor]);

  useEffect(() => {
    if (!open) return;
    if (!defaultOpen) {
      popover.current?.querySelector<HTMLElement>('[role="menuitem"]:not(:disabled)')?.focus();
    }
    const chip = button.current;
    return () => {
      const active = document.activeElement;
      if (refocus.current && (!active || active === document.body)) chip?.focus();
    };
  }, [open, defaultOpen]);

  if (!primary || !entries?.length) return null;

  const tone = overallLimitTone(primary.windows);
  const pillWindows = primary.windows.slice(0, 2);
  const tooltip = primary.windows
    .map((window) => {
      const remaining = clampPercent(window.remainingPercent);
      const reset = formatLimitReset(window.resetsAt, now);
      return `${windowHeading(window)}: ${remaining}% left${reset ? ` (${reset})` : ''}`;
    })
    .join(' · ');

  return (
    <span className="usage-limits-anchor" data-widget="usage_limits">
      <button
        ref={button}
        type="button"
        className="usage-limits-chip"
        data-tone={tone}
        aria-label={`${primary.name} usage limits`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={`${primary.name} · ${tooltip}. Click for details.`}
        onMouseEnter={() => {
          if (nowOverride === undefined) refreshNow();
        }}
        onFocus={() => {
          if (nowOverride === undefined) refreshNow();
        }}
        onClick={(event) => {
          if (open) {
            close();
          } else {
            if (nowOverride === undefined) refreshNow();
            setAnchor(event.currentTarget.getBoundingClientRect());
            if (!limitsOverride) void refreshProviderLimits();
          }
        }}
      >
        {pillWindows.map((window, index) => {
          const remaining = clampPercent(window.remainingPercent);
          const windowTone = limitTone(remaining);
          return (
            <span key={window.id} className="usage-limits-pill-item" data-tone={windowTone}>
              {index > 0 && (
                <span className="usage-limits-sep" aria-hidden="true">
                  ·
                </span>
              )}
              <span className="usage-limits-key">{shortWindowLabel(window)}</span>
              <span className="usage-limits-micro-bar" aria-hidden="true">
                <span
                  className="usage-limits-micro-fill"
                  data-tone={windowTone}
                  style={{ width: `${remaining}%` }}
                />
              </span>
              <span className="usage-limits-pct">{remaining}%</span>
            </span>
          );
        })}
      </button>
      {open &&
        createPortal(
          <ContextMenu
            ref={popover}
            x={anchor.right}
            y={anchor.top - 6}
            end
            className="usage-limits-menu"
            label="Usage limits"
          >
            <div className="usage-limits-popover-body">
              {entries.map((entry) => (
                <section
                  key={entry.account}
                  className="usage-limits-section"
                  aria-label={`${entry.name} usage limits`}
                >
                  <div className="usage-limits-section-head">
                    <strong>{entry.name}</strong>
                    <span className="usage-limits-section-sub">Usage limits</span>
                  </div>
                  <div className="provider-limits-list">
                    {entry.windows.map((window) => (
                      <LimitMeterRow key={window.id} window={window} now={now} />
                    ))}
                  </div>
                </section>
              ))}
            </div>
            <div className="host-chip-footer usage-limits-footer">
              <button
                type="button"
                role="menuitem"
                disabled={refreshing}
                onClick={() =>
                  runRefreshLimits(
                    () => setRefreshing(true),
                    () => setRefreshing(false),
                  )
                }
              >
                {refreshing ? 'Refreshing limits…' : 'Refresh limits'}
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  close();
                  openEndpoints();
                }}
              >
                Manage providers…
              </button>
            </div>
          </ContextMenu>,
          document.body,
        )}
    </span>
  );
}
