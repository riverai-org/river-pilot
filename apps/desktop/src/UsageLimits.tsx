import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ContextMenu } from './ContextMenu';
import { useDismiss } from './hooks';
import {
  allLimitWindows,
  clampPercent,
  formatLimitReset,
  limitTone,
  overallLimitTone,
  primaryLimitWindows,
  refreshProviderLimits,
  selectPrimaryLimits,
  shortWindowLabel,
  topWindowsMirrorNamedPool,
  useProviderLimits,
  windowHeading,
} from './providerLimits';
import {
  formatMicroUsd,
  refreshProviderWallets,
  selectPrimaryWallet,
  useProviderWallets,
  walletTone,
} from './providerWallets';
import type { ProviderLimitWindow, ProviderLimits, ProviderWallet } from './types';

const CLOCK_TICK_MS = 30_000;

/** Shared click handler so every Refresh button counts under one telemetry name. */
function runRefreshLimits(onStart?: () => void, onDone?: () => void, includeWallets = false) {
  onStart?.();
  const tasks = [refreshProviderLimits()];
  if (includeWallets) tasks.push(refreshProviderWallets(true));
  void Promise.allSettled(tasks).finally(() => onDone?.());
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

/** Summarizes alerting (`warn`/`exhausted`) named pools not already represented
 * by `primaryLimitWindows` so inline and status-bar tooltips stay concise yet
 * explain any warning/error colour. */
function otherPoolAlertParts(entry: ProviderLimits): string[] {
  const pools = entry.pools ?? [];
  if (pools.length === 0) return [];
  const shownPoolKey =
    entry.windows.length === 0
      ? pools[0]?.poolKey
      : topWindowsMirrorNamedPool(entry)
        ? entry.primaryPoolKey
        : null;
  return pools
    .filter((pool) => pool.poolKey !== shownPoolKey && overallLimitTone(pool.windows) !== 'ok')
    .map((pool) => {
      const tightest = Math.min(
        ...pool.windows.map((window) => clampPercent(window.remainingPercent)),
      );
      return `${pool.label}: ${tightest}% left`;
    });
}

/** Renders top-level plan windows and/or named per-model usage pools without
 * duplicating a top-level mirror explicitly identified by `primaryPoolKey`. */
function LimitMetersBody({ limits, now }: { limits: ProviderLimits; now: number }) {
  const pools = limits.pools ?? [];
  if (pools.length === 0) {
    return (
      <div className="provider-limits-list">
        {limits.windows.map((window) => (
          <LimitMeterRow key={window.id} window={window} now={now} />
        ))}
      </div>
    );
  }
  const showTopBlock = limits.windows.length > 0 && !topWindowsMirrorNamedPool(limits);
  return (
    <div className="provider-limits-pools">
      {showTopBlock && (
        <div className="provider-limits-pool" data-pool="plan">
          <div className="provider-limits-pool-head">Plan limits</div>
          <div className="provider-limits-list">
            {limits.windows.map((window) => (
              <LimitMeterRow key={window.id} window={window} now={now} />
            ))}
          </div>
        </div>
      )}
      {pools.map((pool) => (
        <div key={pool.poolKey} className="provider-limits-pool" data-pool={pool.poolKey}>
          <div className="provider-limits-pool-head">{pool.label}</div>
          <div className="provider-limits-list">
            {pool.windows.map((window) => (
              <LimitMeterRow key={`${pool.poolKey}:${window.id}`} window={window} now={now} />
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

/**
 * Compact inline summary shown inside a collapsed Settings → Providers row
 * when an account has active usage limits (e.g. "5h 72% · 7d 84%").
 */
export function ProviderLimitsInline({ limits }: { limits: ProviderLimits }) {
  const summaryWindows = primaryLimitWindows(limits);
  if (!summaryWindows.length) return null;
  const tone = overallLimitTone(allLimitWindows(limits));
  const summary = summaryWindows
    .map((window) => `${shortWindowLabel(window)} ${clampPercent(window.remainingPercent)}%`)
    .join(' · ');
  const tooltip = [
    ...summaryWindows.map(
      (window) => `${windowHeading(window)}: ${clampPercent(window.remainingPercent)}% left`,
    ),
    ...otherPoolAlertParts(limits),
  ].join(' · ');
  return (
    <span className="provider-limits-inline" data-tone={tone} title={tooltip}>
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
  const allWindows = allLimitWindows(limits);
  if (!allWindows.length) return null;
  const tone = overallLimitTone(allWindows);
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
      <LimitMetersBody limits={limits} now={now} />
    </section>
  );
}

/**
 * Status-bar usage limits and pay-as-you-go wallet indicator (`usage_limits`
 * widget) and anchored popover.
 * - Shows `%` rolling windows for active metered accounts.
 * - Shows exact `$` available balance cleanly when a pay-as-you-go wallet
 *   account is active (or the only metered/funded account).
 * - Hidden completely when no signed-in provider reports active limits or wallets.
 */
export function StatusLimitsWidget({
  activeAccount,
  openEndpoints,
  limitsOverride,
  walletsOverride,
  defaultOpen = false,
  nowOverride,
}: {
  /** Signed-in account backing the active thread's model route, if any. */
  activeAccount?: string | null;
  openEndpoints(): void;
  /** Optional deterministic limits override for tests and visual previews. */
  limitsOverride?: ProviderLimits[];
  /** Optional deterministic wallets override for tests and visual previews. */
  walletsOverride?: ProviderWallet[];
  /** Opens the popover immediately when mounted (used for visual previews/tests). */
  defaultOpen?: boolean;
  /** Deterministic timestamp override for tests and visual previews. */
  nowOverride?: number;
}) {
  const subscribed = useProviderLimits();
  const subscribedWallets = useProviderWallets();
  const entries = limitsOverride ?? subscribed;
  const walletEntries = useMemo(
    () => walletsOverride ?? (limitsOverride ? [] : (subscribedWallets ?? [])),
    [walletsOverride, limitsOverride, subscribedWallets],
  );
  const primary = useMemo(
    () => selectPrimaryLimits(entries, activeAccount),
    [entries, activeAccount],
  );
  const activeWallet = useMemo(
    () =>
      activeAccount ? walletEntries.find((entry) => entry.account === activeAccount) : undefined,
    [walletEntries, activeAccount],
  );
  const primaryWallet = useMemo(
    () => activeWallet ?? selectPrimaryWallet(walletEntries, activeAccount),
    [activeWallet, walletEntries, activeAccount],
  );
  // Display the `$` wallet chip when the active thread uses that wallet,
  // or when no `%` rolling-window limits exist at all.
  const showWalletChip = !!activeWallet || (!primary && !!primaryWallet);
  const chipWallet = showWalletChip ? primaryWallet : undefined;
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const inside = useMemo(() => [button, popover], []);
  const refocus = useRef(false);
  const hasAny = (!!primary && !!entries?.length) || !!chipWallet;
  const [prevHasAny, setPrevHasAny] = useState(hasAny);
  if (prevHasAny !== hasAny) {
    setPrevHasAny(hasAny);
    if (!hasAny && anchor) setAnchor(null);
  }
  const open = !!anchor && hasAny;
  const close = useCallback(() => {
    refocus.current = !!popover.current?.contains(document.activeElement);
    setAnchor(null);
  }, []);
  useDismiss(open, inside, close);
  const [liveNow, refreshNow] = useLimitClock(open && nowOverride === undefined);
  const now = nowOverride ?? liveNow;

  useEffect(() => {
    if (!defaultOpen || !hasAny || anchor) return;
    const rect = button.current?.getBoundingClientRect();
    if (rect) setAnchor(rect);
  }, [defaultOpen, hasAny, anchor]);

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

  if (!hasAny) return null;

  const primaryWindows = primary ? primaryLimitWindows(primary) : [];
  const tone = chipWallet ? walletTone(chipWallet) : overallLimitTone(allLimitWindows(primary!));
  const pillWindows = primaryWindows.slice(0, 2);
  const poolAlertSummary = !chipWallet && primary ? otherPoolAlertParts(primary) : [];
  const tooltip = chipWallet
    ? `${chipWallet.name} (${chipWallet.walletLabel}) · ${formatMicroUsd(chipWallet.availableMicroUsd)} available. Click for details.`
    : `${primary!.name} · ${[
        ...primaryWindows.map((window) => {
          const remaining = clampPercent(window.remainingPercent);
          const reset = formatLimitReset(window.resetsAt, now);
          return `${windowHeading(window)}: ${remaining}% left${reset ? ` (${reset})` : ''}`;
        }),
        ...poolAlertSummary,
      ].join(' · ')}. Click for details.`;

  return (
    <span className="usage-limits-anchor" data-widget="usage_limits">
      <button
        ref={button}
        type="button"
        className="usage-limits-chip"
        data-tone={tone}
        data-mode={chipWallet ? 'wallet' : 'limits'}
        aria-label={chipWallet ? `${chipWallet.name} balance` : `${primary!.name} usage limits`}
        aria-haspopup="menu"
        aria-expanded={open}
        title={tooltip}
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
            if (!walletsOverride && walletEntries.length > 0) void refreshProviderWallets(true);
          }
        }}
      >
        {chipWallet ? (
          <span className="usage-limits-pill-item usage-wallet-pill" data-tone={tone}>
            <span className="provider-limits-inline-dot" aria-hidden="true" />
            <span className="usage-limits-key">{chipWallet.name}</span>
            <span className="usage-limits-pct">{formatMicroUsd(chipWallet.availableMicroUsd)}</span>
          </span>
        ) : (
          pillWindows.map((window, index) => {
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
          })
        )}
      </button>
      {open &&
        createPortal(
          <ContextMenu
            ref={popover}
            x={anchor.right}
            y={anchor.top - 6}
            end
            className="usage-limits-menu"
            label={chipWallet && !entries?.length ? 'Provider balance' : 'Usage limits'}
          >
            <div className="usage-limits-popover-body">
              {(entries ?? []).map((entry) => (
                <section
                  key={entry.account}
                  className="usage-limits-section"
                  aria-label={`${entry.name} usage limits`}
                >
                  <div className="usage-limits-section-head">
                    <strong>{entry.name}</strong>
                    <span className="usage-limits-section-sub">Usage limits</span>
                  </div>
                  <LimitMetersBody limits={entry} now={now} />
                </section>
              ))}
              {walletEntries.map((wallet) => {
                const wTone = walletTone(wallet);
                return (
                  <section
                    key={`wallet:${wallet.account}`}
                    className="usage-limits-section usage-wallet-section"
                    aria-label={`${wallet.name} balance`}
                    data-tone={wTone}
                  >
                    <div className="usage-limits-section-head">
                      <strong>{wallet.name}</strong>
                      <span className="usage-limits-section-sub">{wallet.walletLabel}</span>
                    </div>
                    <div className="usage-wallet-row">
                      <strong className="usage-wallet-amount" data-tone={wTone}>
                        {formatMicroUsd(wallet.availableMicroUsd)}
                      </strong>
                      <span className="usage-limits-section-sub">
                        {wallet.availableMicroUsd <= 0
                          ? 'Empty balance'
                          : wallet.lowBalance
                            ? 'Low balance'
                            : 'Available credits'}
                      </span>
                    </div>
                  </section>
                );
              })}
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
                    walletEntries.length > 0,
                  )
                }
              >
                {refreshing
                  ? 'Refreshing…'
                  : walletEntries.length > 0 && !entries?.length
                    ? 'Refresh balance'
                    : 'Refresh limits'}
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  close();
                  openEndpoints();
                }}
              >
                {chipWallet ? 'Add credits & providers…' : 'Manage providers…'}
              </button>
            </div>
          </ContextMenu>,
          document.body,
        )}
    </span>
  );
}
