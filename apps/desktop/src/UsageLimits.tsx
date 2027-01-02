import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ChatgptUsageLink, planName } from './ChatgptControls';
import { ProviderIcon } from './ProviderIcon';
import { ReferralUsageRow } from './ReferralChip';
import { SavedResets } from './SavedResets';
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
  useLimitClock,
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
import type { ProviderLimitWindow, ProviderLimits, ProviderWallet, ProviderPreset } from './types';

const URGENCY = { exhausted: 0, warn: 1, ok: 2 };

/** One usage limit window row: heading, remaining percentage, progress bar, and reset caption. */
export function LimitMeterRow({ window, now }: { window: ProviderLimitWindow; now: number }) {
  const remaining = clampPercent(window.remainingPercent);
  const tone = limitTone(remaining);
  const heading = windowHeading(window);
  const resetText = formatLimitReset(window.resetsAt, now);
  const [exact, setExact] = useState(false);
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
      {resetText && window.resetsAt && (
        <button
          className="limit-meter-reset"
          type="button"
          onClick={() => setExact(!exact)}
          title={new Date(window.resetsAt).toLocaleString()}
        >
          <time dateTime={window.resetsAt}>
            {exact ? `Resets ${new Date(window.resetsAt).toLocaleString()}` : resetText}
          </time>
        </button>
      )}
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

const creditFormat = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });

function creditValue({ credits }: ProviderLimits) {
  if (!credits) return null;
  if (credits.unlimited) return 'Unlimited';
  if (!credits.balance) return credits.hasCredits ? 'Available' : 'None';
  const amount = Number(credits.balance);
  return amount > 0 && amount < 0.01
    ? `<${creditFormat.format(0.01)}`
    : creditFormat.format(amount);
}

function creditLabel(limits: ProviderLimits) {
  const { credits } = limits;
  if (!credits) return null;
  if (credits.unlimited) return 'Unlimited credits';
  if (credits.balance) return `${creditValue(limits)} credits left`;
  return credits.hasCredits ? 'Credits available' : 'No credits available';
}

export function CreditBalance({ limits }: { limits: ProviderLimits }) {
  const { credits } = limits;
  if (!credits) return null;
  return (
    <div className="usage-credits">
      <span>Credits remaining</span>
      <span className="usage-credit-value">
        <span title={credits.unlimited ? undefined : credits.balance}>{creditValue(limits)}</span>
        <LastChecked limits={limits} />
      </span>
    </div>
  );
}

/** Renders top-level plan windows and/or named per-model usage pools without
 * duplicating a top-level mirror explicitly identified by `primaryPoolKey`. */
function LimitMetersBody({ limits, now }: { limits: ProviderLimits; now: number }) {
  const pools = limits.pools ?? [];
  const plan = (
    <div className="provider-limits-list">
      {!limits.windows.length && <span>Plan limits not reported</span>}
      {limits.windows.map((window) => (
        <LimitMeterRow key={window.id} window={window} now={now} />
      ))}
    </div>
  );
  if (!pools.length) return plan;
  const showTopBlock = limits.windows.length > 0 && !topWindowsMirrorNamedPool(limits);
  return (
    <div className="provider-limits-pools">
      {showTopBlock && (
        <div className="provider-limits-pool" data-pool="plan">
          <div className="provider-limits-pool-head">Plan limits</div>
          {plan}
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

/** Compact Settings summary, e.g. "5h 72% · 7d 84%". */
export function ProviderLimitsInline({ limits }: { limits: ProviderLimits }) {
  const windows = primaryLimitWindows(limits);
  const summary =
    windows
      .map((window) => `${shortWindowLabel(window)} ${clampPercent(window.remainingPercent)}%`)
      .join(' · ') || creditLabel(limits);
  if (!summary) return null;
  const tooltip = [
    ...windows.map((window) => {
      const at = window.resetsAt && Date.parse(window.resetsAt);
      const reset =
        typeof at === 'number' && Number.isFinite(at)
          ? ` (resets ${new Date(at).toLocaleString()})`
          : '';
      return `${windowHeading(window)}: ${clampPercent(window.remainingPercent)}% left${reset}`;
    }),
    ...otherPoolAlertParts(limits),
    creditLabel(limits),
  ]
    .filter(Boolean)
    .join(' · ');
  return (
    <span
      className="provider-limits-inline"
      data-tone={overallLimitTone(allLimitWindows(limits))}
      title={tooltip}
    >
      <span className="provider-limits-inline-dot" aria-hidden="true" />
      {windows.length ? (
        // Each window with its bar; the text reads as the one line it always was.
        <span className="provider-limits-inline-windows">
          {windows.map((window, at) => {
            const remaining = clampPercent(window.remainingPercent);
            return (
              <Fragment key={window.id}>
                {at > 0 && <span className="provider-limits-inline-sep"> · </span>}
                <span className="provider-limits-inline-window" data-tone={limitTone(remaining)}>
                  <span>{shortWindowLabel(window)}</span>{' '}
                  <span className="provider-limits-inline-bar" aria-hidden="true">
                    <span style={{ width: `${remaining}%` }} />
                  </span>
                  <span>{remaining}%</span>
                </span>
              </Fragment>
            );
          })}
        </span>
      ) : (
        <span>{summary}</span>
      )}
    </span>
  );
}

/** Named pools can have their own limits, even when the summary only shows the plan. */
export function ProviderLimitPools({
  limits,
  nowOverride,
}: {
  limits: ProviderLimits;
  nowOverride?: number;
}) {
  const [liveNow] = useLimitClock(nowOverride === undefined);
  return (
    <section
      aria-label={`${limits.name} usage limits`}
      data-tone={overallLimitTone(allLimitWindows(limits))}
    >
      <LimitMetersBody limits={limits} now={nowOverride ?? liveNow} />
    </section>
  );
}

export function RefreshButton({
  label,
  refresh,
  menu = false,
  disabled = false,
}: {
  label: string;
  refresh(): Promise<unknown>;
  menu?: boolean;
  disabled?: boolean;
}) {
  const [busy, setBusy] = useState(false);
  const title = busy ? 'Refreshing…' : label;
  return (
    <button
      type="button"
      className="provider-refresh"
      role={menu ? 'menuitem' : undefined}
      aria-label={title}
      aria-busy={busy}
      title={title}
      disabled={busy || disabled}
      onClick={() => {
        setBusy(true);
        void refresh().finally(() => setBusy(false));
      }}
    >
      <svg
        aria-hidden="true"
        width="14"
        height="14"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.8"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        <path d="M20 5v6h-6M4 19v-6h6M19.5 10A8 8 0 0 0 5 7M4.5 14A8 8 0 0 0 19 17" />
      </svg>
    </button>
  );
}

export function LastChecked({ limits, now }: { limits: ProviderLimits; now?: number }) {
  const at = limits.checkedAt;
  if (!at || !Number.isFinite(Date.parse(at))) return null;
  const date = new Date(at);
  const minutes =
    now === undefined ? null : Math.max(0, Math.floor((now - date.getTime()) / 60_000));
  const when =
    minutes === null || minutes >= 60
      ? date.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
      : minutes
        ? `${minutes} min ago`
        : 'just now';
  return (
    <time className="muted" dateTime={at} title={date.toLocaleString()}>
      {limits.account === 'chatgpt' ? 'Reported' : 'Checked'}{' '}
      {minutes === null || minutes >= 60 ? `at ${when}` : when}
    </time>
  );
}

/**
 * Status-bar usage limits and pay-as-you-go wallet indicator (`usage_limits`
 * widget) and anchored popover.
 * - Shows `%` rolling windows for active metered accounts.
 * - Shows exact `$` available balance cleanly when a pay-as-you-go wallet
 *   account is active (or the only metered/funded account).
 * - For ChatGPT without a reading, offers the plan dashboard instead of a meter.
 */
export function StatusLimitsWidget({
  activeAccount,
  besideBackend = false,
  markFor,
  chatgptPlan,
  openEndpoints,
  limitsOverride,
  walletsOverride,
  defaultOpen = false,
  nowOverride,
}: {
  /** Signed-in account backing the active thread's model route, if any. */
  activeAccount?: string | null;
  /** The adjacent backend widget already shows this provider's name. */
  besideBackend?: boolean;
  markFor?: (account: string) => ProviderPreset | undefined;
  /** Present only on a ready ChatGPT route. Null means the plan name is unknown. */
  chatgptPlan?: string | null;
  openEndpoints(account: string): void;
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
  const chatgpt = activeAccount === 'chatgpt' && chatgptPlan !== undefined;
  const entries = limitsOverride ?? subscribed;
  const primary = selectPrimaryLimits(
    chatgpt ? entries : entries?.filter((entry) => entry.account !== 'chatgpt'),
    activeAccount,
  );
  const chipWallet = selectPrimaryWallet(
    walletsOverride ?? (limitsOverride ? [] : subscribedWallets),
    activeAccount ?? primary?.account,
  );
  const account = primary?.account ?? chipWallet?.account ?? (chatgpt ? 'chatgpt' : undefined);
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const inside = useMemo(() => [button, popover], []);
  const refocus = useRef(false);
  const [previousAccount, setPreviousAccount] = useState(account);
  if (previousAccount !== account) {
    setPreviousAccount(account);
    setAnchor(null);
  }
  const open = !!anchor && !!account;
  const close = useCallback(() => {
    refocus.current = !!popover.current?.contains(document.activeElement);
    setAnchor(null);
  }, []);
  useDismiss(open, inside, close);
  const [liveNow, refreshNow] = useLimitClock(open && nowOverride === undefined);
  const now = nowOverride ?? liveNow;

  useEffect(() => {
    if (!defaultOpen || !account || anchor) return;
    const rect = button.current?.getBoundingClientRect();
    if (rect) setAnchor(rect);
  }, [defaultOpen, account, anchor]);

  useEffect(() => {
    if (!open) return;
    const chip = button.current;
    return () => {
      const active = document.activeElement;
      if (refocus.current && (!active || active === document.body)) chip?.focus();
    };
  }, [open]);

  if (!account) return null;
  const name = chipWallet?.name ?? primary?.name ?? 'ChatGPT';
  const plan = chatgpt ? planName(chatgptPlan) : '';
  const title = [name, plan].filter(Boolean).join(' ');
  const refreshLabel = chipWallet && !primary ? 'Refresh balance' : 'Refresh limits';
  const primaryWindows = primary ? primaryLimitWindows(primary) : [];
  const tone = chipWallet
    ? walletTone(chipWallet)
    : primary
      ? overallLimitTone(allLimitWindows(primary))
      : 'ok';
  // The limit that is running out comes first: a narrow bar hides the other (`.usage-limits-chip`).
  const pillWindows = primaryWindows
    .slice(0, 2)
    .sort(
      (a, b) => URGENCY[limitTone(a.remainingPercent)] - URGENCY[limitTone(b.remainingPercent)],
    );
  const tooltip = chipWallet
    ? `${chipWallet.name} (${chipWallet.walletLabel}) · ${formatMicroUsd(chipWallet.availableMicroUsd)} available. Click for details.`
    : primary
      ? `${title} · ${[
          ...primaryWindows.map((window) => {
            const remaining = clampPercent(window.remainingPercent);
            const reset = formatLimitReset(window.resetsAt, now);
            return `${windowHeading(window)}: ${remaining}% left${reset ? ` (${reset})` : ''}`;
          }),
          ...otherPoolAlertParts(primary),
          creditLabel(primary),
        ]
          .filter(Boolean)
          .join(' · ')}. Click for details.`
      : `${title} · No usage reading yet`;

  return (
    <span className="usage-limits-anchor" data-widget="usage_limits">
      <button
        ref={button}
        type="button"
        className="usage-limits-chip"
        data-tone={tone}
        data-mode={chipWallet ? 'wallet' : 'limits'}
        aria-label={chipWallet ? `${chipWallet.name} balance` : `${title} usage limits`}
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
            if (!walletsOverride && chipWallet) void refreshProviderWallets(true);
          }
        }}
      >
        {/* Shows only where the bar has no room for a limit (`.usage-limits-icon` in style.css). */}
        <svg className="status-icon usage-limits-icon" viewBox="0 0 24 24" aria-hidden="true">
          {/* Feather's `bar-chart-2` (https://github.com/feathericons/feather). */}
          {/* SPDX-SnippetBegin */}
          {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
          {/* SPDX-License-Identifier: MIT */}
          <path d="M18 20V10M12 20V4M6 20v-6" />
          {/* SPDX-SnippetEnd */}
        </svg>
        {(!besideBackend || plan) && (
          <span className="usage-limits-key">{besideBackend ? plan : title}</span>
        )}
        {!chipWallet && !primary && <span>No usage reading yet</span>}
        {!chipWallet && primary && !pillWindows.length && <span>{creditLabel(primary)}</span>}
        {chipWallet ? (
          <span className="usage-limits-pill-item usage-wallet-pill" data-tone={tone}>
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
            focusOnOpen={!defaultOpen}
            label={chipWallet && !primary ? 'Provider balance' : 'Usage limits'}
          >
            <div className="usage-limits-popover-body">
              <section
                className="usage-limits-section"
                aria-label={primary || !chipWallet ? `${name} usage limits` : `${name} balance`}
              >
                <div className="usage-limits-section-head">
                  <strong>
                    <ProviderIcon preset={markFor?.(account)} name={name} />
                    {title}
                    <RefreshButton
                      menu
                      label={refreshLabel}
                      refresh={() =>
                        Promise.allSettled([
                          refreshProviderLimits(true),
                          chipWallet && refreshProviderWallets(true),
                        ])
                      }
                    />
                  </strong>
                  <span className="usage-limits-section-sub">
                    {chipWallet?.walletLabel ?? 'Usage limits'}
                  </span>
                </div>
                {primary && <LimitMetersBody limits={primary} now={now} />}
                {primary?.credits && (
                  <div className="usage-wallet-row">
                    <span>Credits remaining</span>
                    <strong title={primary.credits.unlimited ? undefined : primary.credits.balance}>
                      {creditValue(primary)}
                    </strong>
                  </div>
                )}
                {!primary && !chipWallet && (
                  <div className="usage-missing">
                    <span>No usage reading yet</span>
                    <ChatgptUsageLink />
                  </div>
                )}
                <ReferralUsageRow account={account} nowOverride={nowOverride} />
                {chipWallet && (
                  <div className="usage-wallet-row">
                    <strong className="usage-wallet-amount" data-tone={tone}>
                      {formatMicroUsd(chipWallet.availableMicroUsd)}
                    </strong>
                    <span className="usage-limits-section-sub">
                      {chipWallet.availableMicroUsd <= 0
                        ? 'Empty balance'
                        : chipWallet.lowBalance
                          ? 'Low balance'
                          : 'Available credits'}
                    </span>
                  </div>
                )}
              </section>
            </div>
            <div className="host-chip-footer usage-limits-footer">
              {chatgpt && <SavedResets menu />}
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  close();
                  openEndpoints(account);
                }}
              >
                {chipWallet ? 'Add credits & providers…' : 'Provider settings…'}
                {primary && <LastChecked limits={primary} now={now} />}
              </button>
            </div>
          </ContextMenu>,
          document.body,
        )}
    </span>
  );
}
