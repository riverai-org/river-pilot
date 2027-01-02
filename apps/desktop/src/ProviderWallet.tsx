import { invoke } from '@tauri-apps/api/core';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { backend } from './api';
import { ChatgptUsageLink, useSignIn } from './ChatgptControls';
import { openWebUrl } from './openLink';
import {
  clearPendingSavedCardCharge,
  createProviderWalletCheckout,
  currentAccountWallet,
  ensureWalletPreset,
  formatCardSummary,
  formatMicroUsd,
  getPendingSavedCardCharge,
  isDefinitePreChargeError,
  isSafeHttpsUrl,
  nonTopUpReason,
  overflowThreadToWallet,
  pollProviderWalletSavedCard,
  refreshProviderWallets,
  setPendingSavedCardCharge,
  topUpProviderWalletSavedCard,
  topupPresetsUsd,
  useAccountWallet,
  usePendingSavedCardCharge,
  useWalletSnapshot,
  walletTone,
  type PendingSavedCardCharge,
} from './providerWallets';
import { useCurrentOffers, useOwnModels } from './model-catalog';
import { isFreeModel, offerView, useOfferTime } from './modelOffer';
import { canInvite, useProviderReferrals } from './providerReferral';
import { ReferralLimitAction } from './ReferralChip';
import { useSharingOffers } from './sharingOffers';
import type { ModelRoute } from './StatusBar';
import type {
  Config,
  ModelOption,
  ProviderConfig,
  ProviderPreset,
  ProviderWallet,
  SavedCardTopupView,
  SharingOffer,
  Thread,
} from './types';

const DEFAULT_SAVED_CARD_POLL_MS = 2_000;
const DEFAULT_SAVED_CARD_POLL_MAX_MS = 120_000;
const DEFAULT_CHECKOUT_POLL_MS = 3_000;
const DEFAULT_CHECKOUT_POLL_MAX_MS = 30_000;

export interface RoutePrivacyInfo {
  kind: 'private' | 'shared';
  label: string;
  /** The model costs nothing to use, which the composer says in place of the label. */
  free?: boolean;
  locked: boolean;
  title: string;
}

function providerForModel(
  config: Pick<Config, 'providers'>,
  model: string,
): ProviderConfig | undefined {
  const slash = model.indexOf('/');
  if (slash <= 0 || slash === model.length - 1) return undefined;
  const id = model.slice(0, slash);
  return config.providers.find((provider) => provider.id === id);
}

/**
 * Resolves the subtle route/privacy indicator for `thread` on `config` using
 * preset capabilities, loaded wallets, and active sharing state (no hardcoded
 * provider IDs):
 * - `<Provider> · private` for wallet-backed providers and any `privacyLocked` thread.
 * - `Free · Data sharing on` ONLY when the active session provider has trace sharing
 *   explicitly enabled (`sharing.enabled === true`) and the thread's model is free on it
 *   (`isFreeModel`, by the offer and the terms `models` lists it with), leaving staff with
 *   sharing off, future private non-sharing plans, and BYOK providers untouched.
 * - `Data sharing on` for that provider's other models, and while a model's terms are not
 *   known. Nothing for one listed as paid for as used: a service shares no paid use, unless
 *   the model is offered only for sharing.
 * - Where the model's terms say whether its next turn is recorded (`recorded`), that decides
 *   between a sharing label and nothing.
 */
export function routePrivacyFor(
  thread: Pick<Thread, 'model' | 'privacyLocked'> | undefined,
  config: Config,
  sharingOffers: readonly SharingOffer[] | undefined,
  wallets?: readonly ProviderWallet[],
  presets?: readonly ProviderPreset[],
  models?: readonly ModelOption[],
  now = Date.now(),
): RoutePrivacyInfo | null {
  if (!thread) return null;
  const model = thread.model || config.defaultModel;
  const provider = model ? providerForModel(config, model) : undefined;
  const account = provider?.credential.startsWith('session:')
    ? provider.credential.slice('session:'.length)
    : '';
  const providerLabel = provider?.name || provider?.id || 'Wallet';
  if (thread.privacyLocked) {
    return {
      kind: 'private',
      label: `${providerLabel} · private`,
      locked: true,
      title: 'This thread will stay private. Usage is billed to your wallet.',
    };
  }
  const preset = provider?.preset
    ? presets?.find((candidate) => candidate.id === provider.preset)
    : undefined;
  const isWalletBacked =
    !!preset?.wallet || (!!account && !!wallets?.some((wallet) => wallet.account === account));
  if (isWalletBacked) {
    return {
      kind: 'private',
      label: `${providerLabel} · private`,
      locked: false,
      title: 'Private zero-data-retention inference billed to your wallet balance.',
    };
  }
  if (account) {
    const sharing = sharingOffers?.find((offer) => offer.account === account);
    const listed = models?.find((entry) => entry.id === model);
    const served = listed?.model ?? model.slice(model.indexOf('/') + 1);
    const offered = !!sharing?.offered && !!sharing.promotion?.models.includes(served);
    if (!sharing?.enabled) return null;
    const terms = offerView(listed?.offer, now) && listed?.offer;
    if (terms?.recorded === false) return null;
    if (isFreeModel(listed?.offer, offered, now)) {
      return {
        kind: 'shared',
        label: 'Free · Data sharing on',
        free: true,
        locked: false,
        title:
          'You’re using a free model with data sharing on. Your messages and the model’s responses are shared with the provider.',
      };
    }
    if (
      !terms?.recorded &&
      terms?.billingMode === 'payg' &&
      !terms.isFree &&
      !terms.requiresTraceSharing
    )
      return null;
    return {
      kind: 'shared',
      label: 'Data sharing on',
      locked: false,
      title:
        'Data sharing is on. Your messages and the model’s responses may be shared with the provider.',
    };
  }
  return null;
}

/** Keep the composer compact; the tooltip and status bar explain sharing. */
export function RoutePrivacyIndicator({
  thread,
  config,
  linked = false,
}: {
  thread: Pick<Thread, 'model' | 'privacyLocked' | 'status'> | undefined;
  config: Config;
  linked?: boolean;
}) {
  const sharing = useSharingOffers();
  const wallets = useWalletSnapshot();
  // A model's own terms say whether it is free, so they are listed while an account shares. The
  // status bar reads the same list.
  const shares = !linked && !!sharing?.some((offer) => offer.enabled);
  const models = useOwnModels(config, shares)?.models;
  // Whether the next turn is recorded can change with a turn, as when it uses up what the plan
  // includes, and while none runs, as when the plan's period begins again. Only the service that
  // says so is asked again.
  const model = thread?.model || config.defaultModel;
  const listed = models?.find((entry) => entry.id === model);
  const says = shares && !thread?.privacyLocked && listed?.offer?.recorded !== undefined;
  useCurrentOffers(
    config,
    says ? listed?.provider : undefined,
    thread?.status === 'running' || thread?.status === 'waiting',
  );
  const now = useOfferTime(models);
  const info = useMemo(
    () =>
      linked ? null : routePrivacyFor(thread, config, sharing, wallets, undefined, models, now),
    [linked, thread, config, sharing, wallets, models, now],
  );
  if (!info) return null;
  return (
    <span
      className="route-privacy-pill"
      data-privacy={info.kind}
      data-locked={info.locked || undefined}
      title={info.title}
      aria-label={info.label}
    >
      <span className="route-privacy-dot" aria-hidden="true" />
      {info.kind === 'private' && (
        <svg
          className="route-privacy-icon"
          viewBox="0 0 12 12"
          width="10"
          height="10"
          aria-hidden="true"
        >
          <rect
            x="2.25"
            y="5.25"
            width="7.5"
            height="5"
            rx="1.2"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.2"
          />
          <path
            d="M4 5.25V3.75a2 2 0 0 1 4 0v1.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.2"
            strokeLinecap="round"
          />
        </svg>
      )}
      <span className="route-privacy-label">{info.free ? 'Free' : info.label}</span>
    </span>
  );
}

/**
 * Compact inline summary shown inside a collapsed Settings → Providers row
 * for a wallet-backed provider (e.g. "Personal · $24.50").
 */
export function ProviderWalletInline({ wallet }: { wallet: ProviderWallet }) {
  const tone = walletTone(wallet);
  const balance = formatMicroUsd(wallet.availableMicroUsd);
  return (
    <span
      className="provider-limits-inline provider-wallet-inline"
      data-tone={tone}
      title={`${wallet.walletLabel}: ${balance} available`}
    >
      <span className="provider-limits-inline-dot" aria-hidden="true" />
      <span>
        {wallet.walletLabel} · {balance}
      </span>
    </span>
  );
}

/**
 * Inline credit top-up flow reusable in both Settings → Providers (`ProviderWalletCard`)
 * and the `429 quota_exhausted` overflow card (`ContinueWithWalletCta`).
 */
export function QuickTopUpPanel({
  wallet,
  onFunded,
  onCancel,
  compact = false,
  savedCardPollMs = DEFAULT_SAVED_CARD_POLL_MS,
  savedCardPollMaxMs = DEFAULT_SAVED_CARD_POLL_MAX_MS,
  checkoutPollMs = DEFAULT_CHECKOUT_POLL_MS,
  checkoutPollMaxMs = DEFAULT_CHECKOUT_POLL_MAX_MS,
}: {
  wallet: ProviderWallet;
  onFunded?(): void;
  onCancel?(): void;
  compact?: boolean;
  savedCardPollMs?: number;
  savedCardPollMaxMs?: number;
  checkoutPollMs?: number;
  checkoutPollMaxMs?: number;
}) {
  const presets = useMemo(() => topupPresetsUsd(wallet.minTopupUsd), [wallet.minTopupUsd]);
  const pendingCharge = usePendingSavedCardCharge(wallet.account, wallet.walletId);
  const [selectedUsd, setSelectedUsd] = useState<number>(() => presets[1] ?? presets[0] ?? 25);
  const [customUsd, setCustomUsd] = useState('');
  const [busy, setBusy] = useState<'saved-card' | 'checkout' | 'polling' | null>(null);
  const [statusMessage, setStatusMessage] = useState('');
  const [actionUrl, setActionUrl] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [checkoutPolling, setCheckoutPolling] = useState(false);

  const pollTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const checkoutBaseline = useRef<number | null>(null);
  const checkoutDeadline = useRef<number>(0);
  const disposed = useRef(false);

  const stopPolling = useCallback(() => {
    if (pollTimer.current !== undefined) {
      clearTimeout(pollTimer.current);
      pollTimer.current = undefined;
    }
    setCheckoutPolling(false);
    checkoutBaseline.current = null;
  }, []);

  useEffect(() => {
    disposed.current = false;
    return () => {
      disposed.current = true;
      if (pollTimer.current !== undefined) {
        clearTimeout(pollTimer.current);
        pollTimer.current = undefined;
      }
    };
  }, []);

  // Watch live wallet updates while Checkout is polling; compare `balanceMicroUsd`
  // (not `availableMicroUsd`, which can increase when an unrelated hold releases).
  useEffect(() => {
    if (!checkoutPolling || checkoutBaseline.current === null) return;
    if (wallet.balanceMicroUsd > checkoutBaseline.current) {
      stopPolling();
      setBusy(null);
      setActionUrl(null);
      setStatusMessage(`Balance updated: ${formatMicroUsd(wallet.availableMicroUsd)} available.`);
      onFunded?.();
    }
  }, [checkoutPolling, wallet.balanceMicroUsd, wallet.availableMicroUsd, stopPolling, onFunded]);

  // Refresh immediately when the desktop window regains focus after browser Checkout.
  useEffect(() => {
    if (!checkoutPolling || typeof window === 'undefined') return;
    const onFocus = () => {
      void refreshProviderWallets(true);
    };
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [checkoutPolling]);

  const effectiveUsd = useMemo(() => {
    const trimmed = customUsd.trim();
    if (!trimmed) return selectedUsd;
    const parsed = Number(trimmed);
    return Number.isFinite(parsed) ? parsed : Number.NaN;
  }, [customUsd, selectedUsd]);

  const amountCents = Number.isFinite(effectiveUsd) ? Math.round(effectiveUsd * 100) : 0;
  const chargedUsd = amountCents / 100;
  const displayAmount = Number.isFinite(effectiveUsd)
    ? Number.isInteger(chargedUsd)
      ? String(chargedUsd)
      : chargedUsd.toFixed(2)
    : String(selectedUsd);

  const amountError = useMemo(() => {
    if (!Number.isFinite(effectiveUsd)) return 'Enter a valid dollar amount.';
    if (chargedUsd < wallet.minTopupUsd) {
      return `Minimum top-up is $${wallet.minTopupUsd}.`;
    }
    if (amountCents > 100_000_000) return 'Amount exceeds the single top-up limit.';
    return '';
  }, [effectiveUsd, chargedUsd, amountCents, wallet.minTopupUsd]);

  const startSavedCardPolling = useCallback(
    (charge: PendingSavedCardCharge, immediate = false) => {
      const paymentId = charge.paymentId;
      if (!paymentId) return;
      if (pollTimer.current !== undefined) {
        clearTimeout(pollTimer.current);
        pollTimer.current = undefined;
      }
      const startedAt = Date.now();
      const tick = async (currentCharge: PendingSavedCardCharge) => {
        if (disposed.current) return;
        try {
          const view = await pollProviderWalletSavedCard(wallet.account, paymentId);
          if (view.status === 'succeeded') {
            clearPendingSavedCardCharge(wallet.account, currentCharge.walletId);
            await refreshProviderWallets(true);
            if (!disposed.current) {
              setBusy(null);
              setActionUrl(null);
              setError('');
              setStatusMessage(`Added $${view.amountUsd.toFixed(2)} to ${wallet.walletLabel}.`);
              onFunded?.();
            }
            return;
          }
          if (view.status === 'failed') {
            clearPendingSavedCardCharge(wallet.account, currentCharge.walletId);
            if (!disposed.current) {
              setBusy(null);
              setActionUrl(null);
              setStatusMessage('');
              setError(view.message || 'Saved-card payment did not complete.');
            }
            return;
          }
          const safeUrl =
            view.redirectUrl && isSafeHttpsUrl(view.redirectUrl)
              ? view.redirectUrl
              : (currentCharge.redirectUrl ?? null);
          const nextStatus = view.status === 'requires_action' ? 'requires_action' : 'pending';
          if (Date.now() - startedAt >= savedCardPollMaxMs) {
            const timeoutMessage =
              'Payment is still processing. Check payment status once verification finishes.';
            setPendingSavedCardCharge(wallet.account, {
              ...currentCharge,
              paymentId,
              redirectUrl: safeUrl,
              status: nextStatus,
              message: timeoutMessage,
              error: undefined,
            });
            if (!disposed.current) {
              setBusy(null);
              setActionUrl(safeUrl);
              setStatusMessage(timeoutMessage);
            }
            return;
          }
          const updatedCharge: PendingSavedCardCharge = {
            ...currentCharge,
            paymentId,
            redirectUrl: safeUrl,
            status: nextStatus,
            message: view.message || currentCharge.message,
            error: undefined,
          };
          setPendingSavedCardCharge(wallet.account, updatedCharge);
          if (disposed.current) return;
          if (safeUrl) setActionUrl(safeUrl);
          pollTimer.current = setTimeout(() => {
            void tick(updatedCharge);
          }, savedCardPollMs);
        } catch (err) {
          const errMsg = err instanceof Error ? err.message : String(err);
          setPendingSavedCardCharge(wallet.account, {
            ...currentCharge,
            paymentId,
            error: errMsg,
          });
          if (disposed.current) return;
          setBusy(null);
          setError(errMsg);
        }
      };
      if (immediate) {
        void tick(charge);
      } else {
        pollTimer.current = setTimeout(() => {
          void tick(charge);
        }, savedCardPollMs);
      }
    },
    [wallet.account, wallet.walletLabel, savedCardPollMs, savedCardPollMaxMs, onFunded],
  );

  const handleSavedCardResult = useCallback(
    async (view: SavedCardTopupView, activeCharge: PendingSavedCardCharge) => {
      if (view.status === 'succeeded') {
        clearPendingSavedCardCharge(wallet.account, activeCharge.walletId);
        await refreshProviderWallets(true);
        if (!disposed.current) {
          setBusy(null);
          setActionUrl(null);
          setError('');
          setStatusMessage(`Added $${view.amountUsd.toFixed(2)} to ${wallet.walletLabel}.`);
          onFunded?.();
        }
        return;
      }
      if (view.status === 'failed') {
        clearPendingSavedCardCharge(wallet.account, activeCharge.walletId);
        if (!disposed.current) {
          setBusy(null);
          setActionUrl(null);
          setStatusMessage('');
          setError(view.message || 'Saved-card payment did not complete.');
        }
        return;
      }
      const safeUrl =
        view.redirectUrl && isSafeHttpsUrl(view.redirectUrl)
          ? view.redirectUrl
          : (activeCharge.redirectUrl ?? null);
      if (view.status === 'requires_action') {
        const message =
          view.message || 'Complete card verification in your browser — checking automatically…';
        const nextCharge: PendingSavedCardCharge = {
          ...activeCharge,
          paymentId: view.paymentId,
          redirectUrl: safeUrl,
          status: 'requires_action',
          message,
          error: undefined,
        };
        setPendingSavedCardCharge(wallet.account, nextCharge);
        if (disposed.current) return;
        if (safeUrl) {
          setActionUrl(safeUrl);
          void openWebUrl(safeUrl).catch(() => {});
        }
        setBusy('polling');
        setError('');
        setStatusMessage(message);
        startSavedCardPolling(nextCharge, false);
        return;
      }
      const message = view.message || 'Processing payment…';
      const nextCharge: PendingSavedCardCharge = {
        ...activeCharge,
        paymentId: view.paymentId,
        redirectUrl: safeUrl,
        status: 'pending',
        message,
        error: undefined,
      };
      setPendingSavedCardCharge(wallet.account, nextCharge);
      if (disposed.current) return;
      setBusy('polling');
      setError('');
      setStatusMessage(message);
      startSavedCardPolling(nextCharge, false);
    },
    [wallet.account, wallet.walletLabel, startSavedCardPolling, onFunded],
  );

  const submitSavedCardCharge = async (retryCharge?: PendingSavedCardCharge) => {
    if (busy) return;
    let activeCharge: PendingSavedCardCharge;
    if (retryCharge) {
      if (retryCharge.paymentId || retryCharge.status === 'submitting') return;
      activeCharge = {
        ...retryCharge,
        status: 'submitting',
        error: undefined,
      };
    } else {
      if (amountError) return;
      const existing = getPendingSavedCardCharge(wallet.account, wallet.walletId);
      if (existing) return;
      activeCharge = {
        requestId: crypto.randomUUID(),
        amountCents,
        walletId: wallet.walletId,
        status: 'submitting',
      };
    }
    stopPolling();
    setError('');
    setStatusMessage('');
    setActionUrl(null);
    try {
      setPendingSavedCardCharge(wallet.account, activeCharge, {
        requireDurable: !retryCharge,
      });
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : String(err);
      setError(errMsg);
      return;
    }
    setBusy('saved-card');
    try {
      const view = await topUpProviderWalletSavedCard(
        wallet.account,
        activeCharge.amountCents,
        activeCharge.requestId,
      );
      await handleSavedCardResult(view, activeCharge);
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : String(err);
      // Only clear on a definite pre-charge 4xx during the initial submission:
      // once an earlier attempt was ambiguous, a later 403/404 only proves the
      // retry was rejected and does not resolve whether the first charge landed.
      if (!retryCharge && isDefinitePreChargeError(err)) {
        clearPendingSavedCardCharge(wallet.account, activeCharge.walletId);
      } else {
        setPendingSavedCardCharge(wallet.account, {
          ...activeCharge,
          status: 'ambiguous',
          error: errMsg,
          message: `Could not confirm whether the $${(activeCharge.amountCents / 100).toFixed(2)} charge completed. Retry to reuse the same payment request safely.`,
        });
      }
      if (disposed.current) return;
      setBusy(null);
      setError(errMsg);
    }
  };

  const checkPendingPaymentStatus = () => {
    if (busy || !pendingCharge?.paymentId) return;
    setError('');
    setBusy('polling');
    setStatusMessage('Checking payment status…');
    startSavedCardPolling(pendingCharge, true);
  };

  const startCheckoutPolling = useCallback(() => {
    const tick = async () => {
      if (disposed.current || checkoutBaseline.current === null) return;
      await refreshProviderWallets(true);
      if (disposed.current || checkoutBaseline.current === null) return;
      const latest = currentAccountWallet(wallet.account);
      if (latest && latest.balanceMicroUsd > checkoutBaseline.current) {
        stopPolling();
        setBusy(null);
        setActionUrl(null);
        setStatusMessage(`Balance updated: ${formatMicroUsd(latest.availableMicroUsd)} available.`);
        onFunded?.();
        return;
      }
      if (Date.now() >= checkoutDeadline.current) {
        stopPolling();
        setBusy(null);
        setStatusMessage('Still waiting on Checkout. Click Refresh after finishing payment.');
        return;
      }
      pollTimer.current = setTimeout(() => {
        void tick();
      }, checkoutPollMs);
    };
    pollTimer.current = setTimeout(() => {
      void tick();
    }, checkoutPollMs);
  }, [wallet.account, checkoutPollMs, stopPolling, onFunded]);

  const startCheckout = async () => {
    if (amountError || busy || pendingCharge) return;
    stopPolling();
    setError('');
    setStatusMessage('');
    setActionUrl(null);
    setBusy('checkout');
    try {
      const view = await createProviderWalletCheckout(wallet.account, amountCents);
      if (disposed.current) return;
      if (!isSafeHttpsUrl(view.checkoutUrl)) {
        throw new Error('Checkout returned an invalid URL.');
      }
      setActionUrl(view.checkoutUrl);
      await openWebUrl(view.checkoutUrl);
      if (disposed.current) return;
      checkoutBaseline.current = wallet.balanceMicroUsd;
      checkoutDeadline.current = Date.now() + checkoutPollMaxMs;
      setCheckoutPolling(true);
      setBusy('polling');
      setStatusMessage('Finish checkout in your browser — checking your balance automatically…');
      startCheckoutPolling();
    } catch (err) {
      if (disposed.current) return;
      setBusy(null);
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  if (!wallet.canTopUp) {
    return (
      <div className="wallet-topup-panel" data-compact={compact || undefined}>
        <p className="muted wallet-non-topup">{nonTopUpReason(wallet)}</p>
        {isSafeHttpsUrl(wallet.billingUrl) && (
          <div className="wallet-topup-actions">
            <button
              type="button"
              onClick={() => {
                if (wallet.billingUrl) void openWebUrl(wallet.billingUrl).catch(() => {});
              }}
            >
              Open Billing
            </button>
            {onCancel && (
              <button type="button" onClick={onCancel}>
                Close
              </button>
            )}
          </div>
        )}
      </div>
    );
  }

  const lockedByPending = !!pendingCharge;
  const displayedError = error || pendingCharge?.error || '';
  const displayedStatus = statusMessage || pendingCharge?.message || '';
  const displayedActionUrl = actionUrl ?? pendingCharge?.redirectUrl ?? null;

  return (
    <div
      className="wallet-topup-panel"
      data-compact={compact || undefined}
      aria-label={`Add ${wallet.name || 'wallet'} credits`}
    >
      <div className="wallet-presets" role="group" aria-label="Credit amount">
        {presets.map((usd) => {
          const active = !customUsd.trim() && selectedUsd === usd;
          return (
            <button
              key={usd}
              type="button"
              className={`wallet-preset${active ? ' active' : ''}`}
              aria-pressed={active}
              disabled={busy !== null || lockedByPending}
              onClick={() => {
                setCustomUsd('');
                setSelectedUsd(usd);
                setError('');
              }}
            >
              ${usd}
            </button>
          );
        })}
        <label className="wallet-custom-amount">
          <span aria-hidden="true">$</span>
          <input
            aria-label="Custom USD amount"
            type="number"
            inputMode="decimal"
            min={wallet.minTopupUsd}
            step="1"
            placeholder={`Min ${wallet.minTopupUsd}`}
            value={customUsd}
            disabled={busy !== null || lockedByPending}
            onChange={(event) => {
              setCustomUsd(event.target.value);
              setError('');
            }}
          />
        </label>
      </div>

      {wallet.hasSavedCard && wallet.cardSummary && (
        <p className="muted wallet-card-summary">
          Saved card: {formatCardSummary(wallet.cardSummary)}
        </p>
      )}

      <div className="wallet-topup-actions">
        {pendingCharge ? (
          pendingCharge.paymentId ? (
            <>
              <button
                type="button"
                className="primary"
                disabled={busy !== null}
                onClick={checkPendingPaymentStatus}
              >
                {busy === 'polling' ? 'Checking status…' : 'Check payment status'}
              </button>
              {pendingCharge.redirectUrl && isSafeHttpsUrl(pendingCharge.redirectUrl) && (
                <button
                  type="button"
                  onClick={() => {
                    if (pendingCharge.redirectUrl) {
                      void openWebUrl(pendingCharge.redirectUrl).catch(() => {});
                    }
                  }}
                >
                  Open 3DS verification
                </button>
              )}
            </>
          ) : (
            <button
              type="button"
              className="primary"
              disabled={busy !== null || pendingCharge.status === 'submitting'}
              onClick={() => void submitSavedCardCharge(pendingCharge)}
            >
              {busy === 'saved-card' || pendingCharge.status === 'submitting'
                ? 'Charging card…'
                : `Retry charge ($${(pendingCharge.amountCents / 100).toFixed(2)})`}
            </button>
          )
        ) : wallet.hasSavedCard ? (
          <>
            <button
              type="button"
              className="primary"
              disabled={busy !== null || !!amountError}
              onClick={() => void submitSavedCardCharge()}
            >
              {busy === 'saved-card' ? 'Charging card…' : `Add $${displayAmount}`}
            </button>
            <button
              type="button"
              disabled={busy !== null || !!amountError}
              onClick={() => void startCheckout()}
            >
              {busy === 'checkout' ? 'Opening checkout…' : 'Use Stripe Checkout…'}
            </button>
          </>
        ) : (
          <button
            type="button"
            className="primary"
            disabled={busy !== null || !!amountError}
            onClick={() => void startCheckout()}
          >
            {busy === 'checkout'
              ? 'Opening checkout…'
              : `Continue to Stripe Checkout ($${displayAmount})`}
          </button>
        )}
        {checkoutPolling && (
          <button
            type="button"
            onClick={() => {
              void refreshProviderWallets(true);
            }}
          >
            Check balance now
          </button>
        )}
        {onCancel && (
          <button
            type="button"
            onClick={() => {
              stopPolling();
              onCancel();
            }}
          >
            Cancel
          </button>
        )}
      </div>

      {!pendingCharge && amountError && (
        <p className="wallet-inline-error" role="alert">
          {amountError}
        </p>
      )}
      {displayedError && (
        <p className="wallet-inline-error" role="alert">
          {displayedError}
        </p>
      )}
      {displayedStatus && (
        <p className="muted wallet-status-note" role="status">
          {displayedStatus}
          {displayedActionUrl && isSafeHttpsUrl(displayedActionUrl) && (
            <>
              {' '}
              <a
                href={displayedActionUrl}
                rel="noopener noreferrer"
                onClick={(event) => {
                  event.preventDefault();
                  void openWebUrl(displayedActionUrl).catch(() => {});
                }}
              >
                Open in browser
              </a>
            </>
          )}
        </p>
      )}
    </div>
  );
}

/**
 * Detailed pay-as-you-go wallet card shown inside an expanded Settings → Providers
 * row for a wallet-backed provider. Displays exact `$` balance, inline top-up controls,
 * clear non-manager / Marketplace / postpaid messaging, and the opt-in auto-overflow toggle.
 */
export function ProviderWalletCard({
  wallet,
  autoOverflow,
  onAutoOverflowChange,
  savingOverflow = false,
  savedCardPollMs,
  checkoutPollMs,
}: {
  wallet: ProviderWallet;
  /** Current value of opt-in `autoOverflowToWallet`; omit on older daemons. */
  autoOverflow?: boolean;
  onAutoOverflowChange?(enabled: boolean): void;
  savingOverflow?: boolean;
  savedCardPollMs?: number;
  checkoutPollMs?: number;
}) {
  const [addingCredits, setAddingCredits] = useState(false);
  const tone = walletTone(wallet);
  const balance = formatMicroUsd(wallet.availableMicroUsd);

  return (
    <section
      className="provider-limits-card provider-wallet-card"
      aria-label={`${wallet.name} wallet`}
      data-tone={tone}
    >
      <div className="provider-limits-card-head">
        <div className="wallet-head-meta">
          <span className="provider-limits-card-title">{wallet.walletLabel}</span>
          {wallet.isTeam && <span className="wallet-team-badge">Team</span>}
        </div>
      </div>

      <div className="wallet-balance-row">
        <strong className="wallet-balance-amount" data-tone={tone}>
          {balance}
        </strong>
        <span className="muted wallet-balance-caption">available credits</span>
        {wallet.canTopUp && !addingCredits && (
          <button
            type="button"
            className="primary wallet-add-btn"
            onClick={() => setAddingCredits(true)}
          >
            Add credits
          </button>
        )}
      </div>

      {(wallet.heldMicroUsd > 0 || wallet.creditLimitMicroUsd > 0) && (
        <p className="muted wallet-breakdown">
          {[
            `Balance ${formatMicroUsd(wallet.balanceMicroUsd)}`,
            wallet.heldMicroUsd > 0 ? `${formatMicroUsd(wallet.heldMicroUsd)} held` : '',
            wallet.creditLimitMicroUsd > 0
              ? `${formatMicroUsd(wallet.creditLimitMicroUsd)} credit limit`
              : '',
          ]
            .filter(Boolean)
            .join(' · ')}
        </p>
      )}

      {wallet.availableMicroUsd <= 0 ? (
        <p className="wallet-warning" data-tone="exhausted" role="status">
          Balance is $0.00. Add credits to run models on {wallet.name || 'this provider'}.
        </p>
      ) : wallet.lowBalance ? (
        <p className="wallet-warning" data-tone="warn" role="status">
          Low balance — add credits to avoid interruptions.
        </p>
      ) : null}

      {wallet.canTopUp ? (
        addingCredits && (
          <QuickTopUpPanel
            wallet={wallet}
            onFunded={() => setAddingCredits(false)}
            onCancel={() => setAddingCredits(false)}
            savedCardPollMs={savedCardPollMs}
            checkoutPollMs={checkoutPollMs}
          />
        )
      ) : (
        <div className="wallet-non-topup-row">
          <p className="muted wallet-non-topup">{nonTopUpReason(wallet)}</p>
          {isSafeHttpsUrl(wallet.billingUrl) && (
            <button
              type="button"
              onClick={() => {
                if (wallet.billingUrl) void openWebUrl(wallet.billingUrl).catch(() => {});
              }}
            >
              Open Billing
            </button>
          )}
        </div>
      )}

      {autoOverflow !== undefined && onAutoOverflowChange && (
        <div className="wallet-overflow-setting">
          <label className="check">
            <input
              type="checkbox"
              checked={autoOverflow}
              disabled={savingOverflow}
              onChange={(event) => onAutoOverflowChange(event.target.checked)}
            />
            <span>Auto-overflow when limit reached</span>
          </label>
          <p className="muted wallet-overflow-note">
            Automatically switch a thread to private {wallet.name || 'wallet'} credits when a free
            provider reaches its usage limit and {wallet.name || 'this provider'} serves the same
            model with available balance. Once switched, that thread stays private on{' '}
            {wallet.name || 'this provider'}.
          </p>
        </div>
      )}
    </section>
  );
}

/** The service's structured error, not the localized explanation preceding it. */
function recoveryActions(text: string) {
  const raw = text.includes('\n\n') ? text.slice(text.lastIndexOf('\n\n') + 2) : text;
  const brace = raw.indexOf('{');
  if (brace < 0) return;
  try {
    const { error } = JSON.parse(raw.slice(brace)) as {
      error?: { code?: unknown; type?: unknown; resets_at?: unknown; reset_at?: unknown };
    };
    if (!error) return;
    const status = /\bHTTP (\d{3})\b/.exec(raw.slice(0, brace))?.[1];
    const billing =
      (status === '402' && error.code === 'payment_required') ||
      (status === '429' && error.code === 'quota_exhausted');
    const overflow = [error.code, error.type].some(
      (code) => code === 'quota_exhausted' || code === 'insufficient_quota',
    );
    const planLimit =
      (status === '429' || raw.startsWith('stream error:')) &&
      [error.code, error.type].includes('usage_limit_reached');
    if (billing || overflow || planLimit)
      return { billing, overflow, planLimit, reset: error.reset_at ?? error.resets_at };
  } catch {
    return;
  }
}

/** As in core's parse_reset_timestamp: Unix seconds or an RFC 3339 time. */
function reportedReset(raw: unknown) {
  const value = typeof raw === 'string' && /^\d+$/.test(raw) ? Number(raw) : raw;
  if (
    typeof value === 'number' &&
    Number.isInteger(value) &&
    value > 0 &&
    value * 1000 < Date.UTC(10000, 0)
  ) {
    return new Date(value * 1000);
  }
  if (
    typeof value === 'string' &&
    /^\d{4}-\d\d-\d\dT.*(?:Z|[+-]\d\d:\d\d)$/.test(value) &&
    Number.isFinite(Date.parse(value))
  ) {
    return new Date(value);
  }
}

export function isQuotaExhaustedErrorText(text: string): boolean {
  return !!recoveryActions(text)?.overflow;
}

/**
 * Crisp `Continue with <wallet>` CTA shown on free-tier `429 quota_exhausted`
 * cards (`NoticeCards` and inline turn error cards), strictly bound to the
 * failing `threadId`. Never promotes hosted subscription plans.
 */
export function ContinueWithWalletCta({
  model,
  threadId,
  targetPreset,
  targetName,
  config,
  openProviders,
  onSwitched,
  fail,
}: {
  model: string;
  /** The specific thread that hit quota; strictly required so unrelated threads are never switched. */
  threadId: string;
  /** Target wallet preset ID from `overflowTarget.preset` or preset capability discovery. */
  targetPreset?: string;
  /** Optional display name for the target wallet preset before it is configured locally. */
  targetName?: string;
  config?: Pick<Config, 'providers' | 'signIns'>;
  openProviders?(): void;
  onSwitched?(): void;
  fail?(error: unknown): void;
}) {
  const wallets = useWalletSnapshot();
  const walletAccounts = useMemo(
    () => new Set((wallets ?? []).map((entry) => entry.account)),
    [wallets],
  );
  const walletProvider = useMemo(
    () =>
      config?.providers.find((provider) => {
        if (targetPreset && (provider.preset === targetPreset || provider.id === targetPreset)) {
          return true;
        }
        const acct = provider.credential.startsWith('session:')
          ? provider.credential.slice('session:'.length)
          : '';
        return !!acct && walletAccounts.has(acct);
      }),
    [config?.providers, targetPreset, walletAccounts],
  );
  const [ensuredAccount, setEnsuredAccount] = useState<string | null>(null);
  const [ensuredProviderId, setEnsuredProviderId] = useState<string | null>(null);
  const account = useMemo(() => {
    if (ensuredAccount) return ensuredAccount;
    const cred = walletProvider?.credential ?? '';
    if (cred.startsWith('session:')) return cred.slice('session:'.length);
    return targetPreset || '';
  }, [ensuredAccount, walletProvider?.credential, targetPreset]);
  const hasSignIn = !!account && (!!config?.signIns?.[account] || ensuredAccount === account);
  const signIn = useSignIn(account, hasSignIn);
  const wallet = useAccountWallet(account || undefined);

  const [busy, setBusy] = useState<'sign-in' | 'switch' | null>(null);
  const [awaitingSignIn, setAwaitingSignIn] = useState(false);
  const [showTopUp, setShowTopUp] = useState(false);
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');

  const [resolvedPresetName, setResolvedPresetName] = useState<string | null>(null);
  useEffect(() => {
    if (walletProvider?.name || wallet?.name || targetName || !targetPreset) return;
    let active = true;
    void backend<ProviderPreset[]>('provider_presets', {})
      .then((presets) => {
        if (!active || !Array.isArray(presets)) return;
        const match = presets.find((entry) => entry.id === targetPreset);
        setResolvedPresetName(match?.name ?? null);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, [walletProvider?.name, wallet?.name, targetName, targetPreset]);

  const walletProviderId = ensuredProviderId ?? walletProvider?.id;
  const targetLabel =
    walletProvider?.name || wallet?.name || targetName || resolvedPresetName || 'wallet credits';
  const signedInReady = hasSignIn && !!signIn.status?.signedIn && signIn.status.ready;
  const funded = !!wallet && wallet.availableMicroUsd > 0;

  const switchAndResume = useCallback(async () => {
    setBusy('switch');
    setError('');
    setStatus('');
    try {
      await overflowThreadToWallet(threadId, model, walletProviderId);
      setShowTopUp(false);
      setStatus(`Continuing privately on ${targetLabel} credits.`);
      onSwitched?.();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(msg);
      fail?.(err);
    } finally {
      setBusy(null);
    }
  }, [threadId, model, walletProviderId, targetLabel, onSwitched, fail]);

  // Once OAuth sign-in completes after clicking the CTA, automatically continue or open top-up.
  useEffect(() => {
    if (!awaitingSignIn || !signedInReady || !account) return;
    let active = true;
    void (async () => {
      await refreshProviderWallets(true);
      if (!active) return;
      setAwaitingSignIn(false);
      const latest = currentAccountWallet(account);
      if (latest && latest.availableMicroUsd > 0) {
        await switchAndResume();
      } else {
        setShowTopUp(true);
        setStatus(`Signed in to ${targetLabel}. Add credits below to continue privately.`);
      }
    })();
    return () => {
      active = false;
    };
  }, [awaitingSignIn, signedInReady, account, targetLabel, switchAndResume]);

  const startSignIn = async () => {
    setBusy('sign-in');
    setError('');
    setStatus('');
    try {
      let signInAccount = account;
      if (!walletProvider || !hasSignIn) {
        let presetId = targetPreset;
        if (!presetId) {
          const presets = await backend<ProviderPreset[]>('provider_presets', {});
          presetId = Array.isArray(presets)
            ? presets.find((entry) => !!entry.wallet && !!entry.oauth)?.id
            : undefined;
        }
        if (!presetId) {
          openProviders?.();
          return;
        }
        // Atomically ensure the wallet preset on the host daemon under its config
        // save lock so we never overwrite concurrent provider edits from a stale snapshot.
        const ensured = await ensureWalletPreset(presetId);
        signInAccount = ensured.account;
        setEnsuredAccount(ensured.account);
        setEnsuredProviderId(ensured.providerId);
      }
      if (!signInAccount) {
        openProviders?.();
        return;
      }
      await invoke('sign_in_begin', { account: signInAccount });
      setAwaitingSignIn(true);
      setStatus(`Finish signing in to ${targetLabel} in your browser…`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  };

  const handleClick = () => {
    if (busy) return;
    if (!signedInReady) {
      void startSignIn();
      return;
    }
    if (!funded) {
      setShowTopUp(true);
      if (!wallet) void refreshProviderWallets(true);
      return;
    }
    void switchAndResume();
  };

  return (
    <div
      className="overflow-cta"
      data-state={funded ? 'funded' : signedInReady ? 'zero' : 'sign-in'}
    >
      <button type="button" className="primary" disabled={busy !== null} onClick={handleClick}>
        {busy === 'sign-in'
          ? `Opening ${targetLabel} sign-in…`
          : busy === 'switch'
            ? `Switching to ${targetLabel}…`
            : `Continue with ${targetLabel}`}
      </button>
      {signedInReady && wallet && !showTopUp && (
        <span className="muted overflow-cta-meta">
          {funded
            ? `${formatMicroUsd(wallet.availableMicroUsd)} available · private`
            : '$0.00 balance · add credits to continue'}
        </span>
      )}
      {status && (
        <p className="muted overflow-cta-status" role="status">
          {status}
        </p>
      )}
      {error && (
        <p className="wallet-inline-error" role="alert">
          {error}
        </p>
      )}
      {showTopUp &&
        signedInReady &&
        (wallet ? (
          <QuickTopUpPanel
            wallet={wallet}
            compact
            onFunded={() => {
              void switchAndResume();
            }}
            onCancel={() => setShowTopUp(false)}
          />
        ) : (
          <p className="muted overflow-cta-status" role="status">
            Loading {targetLabel} wallet…
          </p>
        ))}
    </div>
  );
}

export interface RecoverySource {
  model: string;
  threadId: string;
  config: Pick<Config, 'providers' | 'signIns'>;
  privacyLocked: boolean;
}

async function recoveryRoute({ model, config }: RecoverySource) {
  let provider = providerForModel(config, model);
  let bare = model.slice(model.indexOf('/') + 1);
  if (!provider) {
    // A bare model can be listed by several providers. Ask the host that
    // routes the request instead of guessing from a name or account order.
    const route = await backend<ModelRoute>('model_route', { model });
    provider = config.providers.find((p) => p.id === route.provider);
    if (
      !provider ||
      provider.baseUrl !== route.baseUrl ||
      provider.credential !== `session:${route.account}`
    )
      return;
    bare = route.model;
  }
  if (!bare || !provider.preset || !provider.credential.startsWith('session:')) return;
  const presets = await backend<ProviderPreset[]>('provider_presets', {});
  if (Array.isArray(presets)) return { provider, model: bare, presets };
}

/** Only a failed local turn needs a preset lookup. A provider's display name
 * and an error message alone never qualify it for managed billing. */
export function InlineRecovery({
  source,
  text,
  openProviders,
  openBilling,
  fail,
}: {
  source: RecoverySource;
  text: string;
  openProviders(): void;
  openBilling?(providerId: string): void;
  fail(error: unknown): void;
}) {
  const actions = useMemo(() => recoveryActions(text), [text]);
  const [resolved, setResolved] = useState<{
    source: RecoverySource;
    route: NonNullable<Awaited<ReturnType<typeof recoveryRoute>>>;
  }>();
  useEffect(() => {
    if (!actions) return;
    let active = true;
    void recoveryRoute(source)
      .then((route) => {
        if (active) setResolved(route ? { source, route } : undefined);
      })
      .catch(() => {
        if (active) setResolved(undefined);
      });
    return () => {
      active = false;
    };
  }, [actions, source]);

  const referrals = useProviderReferrals();
  const { threadId, config, privacyLocked } = source;
  if (!actions || resolved?.source.threadId !== threadId || resolved.source.model !== source.model)
    return null;
  const { provider, model, presets } = resolved.route;
  // Adding the wallet publishes a fresh config mid-sign-in. Keep the pending
  // action mounted during revalidation, but never across a changed binding.
  const current = config.providers.find((p) => p.id === provider.id);
  if (
    !current ||
    current.credential !== provider.credential ||
    current.preset !== provider.preset ||
    current.baseUrl !== provider.baseUrl ||
    current.api !== provider.api
  )
    return null;
  const preset = presets.find((entry) => entry.id === provider.preset);
  if (!preset) return null;
  const account = provider.credential.slice('session:'.length);
  const rewardedInvite = !!referrals?.some(
    (entry) => entry.account === account && entry.inviterRewarded && canInvite(entry),
  );
  if (
    actions.planLimit &&
    account === 'chatgpt' &&
    preset.signIn === 'chatgpt' &&
    preset.providers.some((p) => p.baseUrl === provider.baseUrl && p.api === provider.api)
  ) {
    // The failed request can predate a sign-in change. Its reported reset
    // belongs to this turn, never to the current account's live meters.
    const reset = reportedReset(actions.reset);
    return (
      <div className="error-overflow-actions">
        <span>
          This request reached a ChatGPT usage limit.
          {reset && ` Reported reset: ${reset.toLocaleString()}.`}
        </span>{' '}
        <ChatgptUsageLink />
      </div>
    );
  }
  const manage =
    actions.billing &&
    openBilling &&
    preset.billing?.product === 'river_pilot' &&
    preset.oauth &&
    config.signIns?.[account]?.issuer === preset.oauth.issuer &&
    preset.providers.some((p) => p.baseUrl === provider.baseUrl && p.api === provider.api);
  const target =
    actions.overflow &&
    !privacyLocked &&
    preset.sharing &&
    !preset.wallet &&
    presets.find((entry) => entry.id !== preset.id && !!entry.wallet && !!entry.oauth);
  // A reached limit is when more usage is wanted: the account's invite, if inviting gives it any.
  const invite = actions.overflow && !!preset.referral && rewardedInvite;
  if (!manage && !target && !invite) return null;
  return (
    <div className="error-overflow-actions">
      {invite && <ReferralLimitAction account={account} />}
      {manage && (
        <button type="button" className="primary" onClick={() => openBilling(provider.id)}>
          Manage billing
        </button>
      )}
      {target && (
        <ContinueWithWalletCta
          key={provider.id}
          model={model}
          threadId={threadId}
          targetPreset={target.id}
          targetName={target.name}
          config={config}
          openProviders={openProviders}
          fail={fail}
        />
      )}
    </div>
  );
}
