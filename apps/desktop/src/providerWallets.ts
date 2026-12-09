import { useEffect, useSyncExternalStore } from 'react';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { selfHostId } from './hosts';
import { rowsStore, type Changes } from './rows';
import type {
  CheckoutTopupView,
  ProviderWallet,
  ProviderWalletBillingRail,
  ProviderWalletCardSummary,
  ProviderWalletsList,
  SavedCardTopupView,
  Thread,
} from './types';

/** Visual severity of a wallet based on available balance and low-balance flag. */
export type WalletTone = 'ok' | 'warn' | 'exhausted';

/** Lifecycle state of an unresolved saved-card top-up attempt kept across panel closure. */
export type PendingSavedCardStatus = 'submitting' | 'ambiguous' | 'requires_action' | 'pending';

/** Durable saved-card top-up identity preserved across panel closure, reauthentication, window reloads, and restarts. */
export interface PendingSavedCardCharge {
  requestId: string;
  amountCents: number;
  walletId: string;
  paymentId?: string;
  redirectUrl?: string | null;
  status: PendingSavedCardStatus;
  message?: string;
  error?: string;
}

const PENDING_CHARGES_STORAGE_KEY = 'provider-wallets.pending-saved-card-charges.v1';

function pendingChargeKey(account: string, walletId: string): string {
  return `${account}:${walletId}`;
}

/**
 * Returns true only for definite pre-charge validation or non-indeterminate 4xx
 * rejections where Console could not have charged the card. Network errors,
 * timeouts, 408/409, 5xx, and parse errors return false so the caller keeps the
 * original `requestId` for idempotent retry.
 */
export function isDefinitePreChargeError(error: unknown): boolean {
  const msg = error instanceof Error ? error.message : String(error ?? '');
  if (
    /Top-up amount must be between/i.test(msg) ||
    /is not signed in, or does not expose a wallet/i.test(msg) ||
    /does not support saved-card top-ups/i.test(msg) ||
    /must be a non-empty identifier/i.test(msg)
  ) {
    return true;
  }
  const httpMatch = /\bHTTP\s+(\d{3})\b/i.exec(msg);
  if (httpMatch) {
    const code = Number(httpMatch[1]);
    return code >= 400 && code < 500 && code !== 408 && code !== 409;
  }
  return false;
}

const POLL_MS = 3 * 60_000;
const VISIBILITY_STALE_MS = 60_000;
const TURN_DEBOUNCE_MS = 1_200;

const VALID_RAILS = new Set<ProviderWalletBillingRail>([
  'stripe',
  'aws_marketplace',
  'postpaid',
  'unconfigured',
  'unknown',
]);

/** Validates that `raw` is a clean `https://` URL with no embedded credentials. */
export function isSafeHttpsUrl(raw: string | null | undefined): raw is string {
  if (!raw || typeof raw !== 'string') return false;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048) return false;
  try {
    const parsed = new URL(trimmed);
    return (
      parsed.protocol === 'https:' &&
      parsed.hostname.length > 0 &&
      !parsed.username &&
      !parsed.password
    );
  } catch {
    return false;
  }
}

/**
 * Formats an exact micro-USD balance as a USD dollar string (e.g. `24_500_000` -> `$24.50`).
 * Positive sub-cent dust (`0 < microUsd < 10_000`) renders as `<$0.01` so non-zero balances
 * are never confused with `$0.00`.
 */
export function formatMicroUsd(microUsd: number): string {
  if (!Number.isFinite(microUsd) || microUsd === 0) return '$0.00';
  const negative = microUsd < 0;
  const abs = Math.abs(microUsd);
  if (abs > 0 && abs < 10_000) return negative ? '-<$0.01' : '<$0.01';
  const cents = Math.floor(abs / 10_000);
  const dollars = Math.floor(cents / 100);
  const remCents = cents % 100;
  const whole = dollars.toLocaleString('en-US');
  const padded = String(remCents).padStart(2, '0');
  return `${negative ? '-' : ''}$${whole}.${padded}`;
}

/** Severity tone for a wallet snapshot. */
export function walletTone(
  wallet: Pick<ProviderWallet, 'availableMicroUsd' | 'lowBalance'>,
): WalletTone {
  if (wallet.availableMicroUsd <= 0) return 'exhausted';
  if (wallet.lowBalance) return 'warn';
  return 'ok';
}

/** Standard dollar presets respecting `minTopupUsd`. */
export function topupPresetsUsd(minTopupUsd: number): number[] {
  const min = Math.max(1, Math.ceil(Number.isFinite(minTopupUsd) ? minTopupUsd : 10));
  const defaults = [10, 25, 50, 100].filter((amount) => amount >= min);
  if (!defaults.includes(min)) defaults.unshift(min);
  if (defaults.length < 3) {
    const extra = [min * 2, min * 5].filter((amount) => !defaults.includes(amount));
    defaults.push(...extra);
  }
  return defaults.slice(0, 4);
}

/** Formats a saved card's nullable brand, last4, and expiry cleanly (never PANs). */
export function formatCardSummary(card: ProviderWalletCardSummary): string {
  const brand =
    typeof card.brand === 'string'
      ? card.brand
          .trim()
          .split(/[\s_-]+/)
          .filter(Boolean)
          .map((word) => word[0].toUpperCase() + word.slice(1).toLowerCase())
          .join(' ')
      : '';
  const last4 =
    typeof card.last4 === 'string' && /^\d{4}$/.test(card.last4.trim()) ? card.last4.trim() : '';
  const hasExp =
    typeof card.expMonth === 'number' &&
    typeof card.expYear === 'number' &&
    card.expMonth >= 1 &&
    card.expMonth <= 12;
  const exp = hasExp ? `exp ${String(card.expMonth).padStart(2, '0')}/${card.expYear}` : '';
  const parts: string[] = [];
  if (brand && last4) parts.push(`${brand} ···· ${last4}`);
  else if (last4) parts.push(`Card ···· ${last4}`);
  else if (brand) parts.push(brand);
  if (exp) parts.push(exp);
  return parts.join(' · ') || 'Saved card';
}

/** Explains why `!wallet.canTopUp` so non-admins, Marketplace, and postpaid users know what to do. */
export function nonTopUpReason(wallet: Pick<ProviderWallet, 'billingRail' | 'isTeam'>): string {
  if (wallet.billingRail === 'aws_marketplace') {
    return 'Billing is managed through AWS Marketplace.';
  }
  if (wallet.billingRail === 'postpaid') {
    return 'This account uses postpaid invoicing.';
  }
  if (wallet.isTeam) {
    return 'Ask a team admin to add credits.';
  }
  return 'Manage provider billing to add credits.';
}

/** Picks the wallet to highlight in the status bar: active account first, else first wallet. */
export function selectPrimaryWallet(
  entries: readonly ProviderWallet[] | undefined,
  activeAccount?: string | null,
): ProviderWallet | undefined {
  if (!entries?.length) return undefined;
  if (activeAccount) {
    const exact = entries.find((entry) => entry.account === activeAccount);
    if (exact) return exact;
  }
  return entries[0];
}

let current: ProviderWallet[] | undefined;
const listeners = new Set<() => void>();
const byAccount = new Map<string, ProviderWallet>();
const pendingCharges = new Map<string, PendingSavedCardCharge>();
const pendingChargeListeners = new Set<() => void>();
const configuredAccounts = new Set<string>();
const seenSignIn = new Map<string, number>();
const threadStates = new Map<string, { status: string }>();
let loading: Promise<void> | undefined;
let pendingAgain = false;
let pendingForce = false;
let generation = 0;
let lastRefreshedAt = 0;
let turnTimer: ReturnType<typeof setTimeout> | undefined;

function publish() {
  current = [...byAccount.values()];
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const snapshot = () => current;

function loadPersistedPendingCharges(): void {
  try {
    const storage = typeof globalThis !== 'undefined' ? globalThis.localStorage : undefined;
    const raw = storage?.getItem(PENDING_CHARGES_STORAGE_KEY);
    if (!raw) return;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return;
    for (const [storageKey, entry] of Object.entries(parsed as Record<string, unknown>)) {
      if (!storageKey || !entry || typeof entry !== 'object') continue;
      const obj = entry as Record<string, unknown>;
      const requestId = typeof obj.requestId === 'string' ? obj.requestId.trim() : '';
      const amountCents =
        typeof obj.amountCents === 'number' &&
        Number.isInteger(obj.amountCents) &&
        obj.amountCents > 0
          ? obj.amountCents
          : 0;
      const walletId =
        typeof obj.walletId === 'string' && obj.walletId.trim() ? obj.walletId.trim() : '';
      const rawStatus = obj.status;
      if (
        !requestId ||
        amountCents <= 0 ||
        !walletId ||
        (rawStatus !== 'submitting' &&
          rawStatus !== 'ambiguous' &&
          rawStatus !== 'requires_action' &&
          rawStatus !== 'pending')
      ) {
        continue;
      }
      // An in-flight submission interrupted by a window reload or app restart is
      // ambiguous and must be retried/resolved with the same requestId.
      const status: PendingSavedCardStatus = rawStatus === 'submitting' ? 'ambiguous' : rawStatus;
      const paymentId =
        typeof obj.paymentId === 'string' && obj.paymentId.trim()
          ? obj.paymentId.trim()
          : undefined;
      const redirectUrl =
        typeof obj.redirectUrl === 'string' && isSafeHttpsUrl(obj.redirectUrl)
          ? obj.redirectUrl
          : null;
      const message = typeof obj.message === 'string' ? obj.message : undefined;
      const error = typeof obj.error === 'string' ? obj.error : undefined;
      pendingCharges.set(storageKey, {
        requestId,
        amountCents,
        walletId,
        ...(paymentId ? { paymentId } : {}),
        ...(redirectUrl ? { redirectUrl } : {}),
        status,
        ...(message
          ? { message }
          : status === 'ambiguous'
            ? {
                message: `Could not confirm whether the $${(amountCents / 100).toFixed(2)} charge completed. Retry to reuse the same payment request safely.`,
              }
            : {}),
        ...(error ? { error } : {}),
      });
    }
  } catch {
    // Ignore storage read/parse failures cleanly.
  }
}

function persistPendingCharges(
  source: Map<string, PendingSavedCardCharge> = pendingCharges,
  requireDurable = false,
): void {
  const storage = typeof globalThis !== 'undefined' ? globalThis.localStorage : undefined;
  if (!storage) {
    if (requireDurable) {
      throw new Error(
        'Could not save the payment request locally before charging. Use Stripe Checkout instead.',
      );
    }
    return;
  }
  try {
    if (source.size === 0) {
      storage.removeItem(PENDING_CHARGES_STORAGE_KEY);
      return;
    }
    const payload: Record<string, PendingSavedCardCharge> = {};
    for (const [key, charge] of source.entries()) {
      payload[key] = charge;
    }
    storage.setItem(PENDING_CHARGES_STORAGE_KEY, JSON.stringify(payload));
  } catch {
    if (requireDurable) {
      throw new Error(
        'Could not save the payment request locally before charging (local storage full or unavailable). Use Stripe Checkout instead.',
      );
    }
    // Ignore quota or unavailable storage errors on non-initial cleanup/status updates.
  }
}

loadPersistedPendingCharges();

function notifyPendingChargeListeners() {
  for (const listener of pendingChargeListeners) listener();
}

function publishPendingCharges() {
  persistPendingCharges(pendingCharges, false);
  notifyPendingChargeListeners();
}

function subscribePendingCharges(listener: () => void) {
  pendingChargeListeners.add(listener);
  return () => {
    pendingChargeListeners.delete(listener);
  };
}

/** Reads the unresolved saved-card top-up for `(account, walletId)`, if any. */
export function getPendingSavedCardCharge(
  account: string,
  walletId: string,
): PendingSavedCardCharge | undefined {
  return pendingCharges.get(pendingChargeKey(account, walletId));
}

/**
 * Persists an unresolved saved-card top-up for `(account, walletId)` across closure,
 * reauth, and restarts. When `requireDurable` is true, throws BEFORE mutating in-memory
 * state if local storage cannot durably persist the payment identity.
 */
export function setPendingSavedCardCharge(
  account: string,
  charge: PendingSavedCardCharge,
  options?: { requireDurable?: boolean },
): void {
  const key = pendingChargeKey(account, charge.walletId);
  if (options?.requireDurable) {
    const next = new Map(pendingCharges);
    next.set(key, charge);
    persistPendingCharges(next, true);
    pendingCharges.set(key, charge);
    notifyPendingChargeListeners();
    return;
  }
  pendingCharges.set(key, charge);
  publishPendingCharges();
}

/** Clears the unresolved saved-card top-up for `(account, walletId)` once terminal or rejected pre-charge. */
export function clearPendingSavedCardCharge(account: string, walletId: string): void {
  if (pendingCharges.delete(pendingChargeKey(account, walletId))) publishPendingCharges();
}

/** Subscribes reactively to any unresolved saved-card top-up for `(account, walletId)`. */
export function usePendingSavedCardCharge(
  account: string | undefined,
  walletId: string | undefined,
): PendingSavedCardCharge | undefined {
  const get = () => {
    if (!account || !walletId) return undefined;
    return pendingCharges.get(pendingChargeKey(account, walletId));
  };
  return useSyncExternalStore(subscribePendingCharges, get, get);
}

function sanitizeCard(raw: unknown): ProviderWalletCardSummary | null {
  if (!raw || typeof raw !== 'object') return null;
  const candidate = raw as Partial<ProviderWalletCardSummary>;
  let brand: string | null = null;
  if (candidate.brand !== undefined && candidate.brand !== null) {
    if (typeof candidate.brand !== 'string') return null;
    const trimmed = candidate.brand.trim();
    if (!trimmed || trimmed.length > 32 || !/^[A-Za-z0-9 _-]+$/.test(trimmed)) return null;
    brand = trimmed;
  }
  let last4: string | null = null;
  if (candidate.last4 !== undefined && candidate.last4 !== null) {
    if (typeof candidate.last4 !== 'string' || !/^\d{4}$/.test(candidate.last4.trim())) return null;
    last4 = candidate.last4.trim();
  }
  let expMonth: number | null = null;
  if (candidate.expMonth !== undefined && candidate.expMonth !== null) {
    if (
      typeof candidate.expMonth !== 'number' ||
      !Number.isInteger(candidate.expMonth) ||
      candidate.expMonth < 1 ||
      candidate.expMonth > 12
    ) {
      return null;
    }
    expMonth = candidate.expMonth;
  }
  let expYear: number | null = null;
  if (candidate.expYear !== undefined && candidate.expYear !== null) {
    if (
      typeof candidate.expYear !== 'number' ||
      !Number.isInteger(candidate.expYear) ||
      candidate.expYear < 2000 ||
      candidate.expYear > 2199
    ) {
      return null;
    }
    expYear = candidate.expYear;
  }
  if (brand === null && last4 === null && expMonth === null && expYear === null) return null;
  return { brand, last4, expMonth, expYear };
}

function sanitizeWallet(raw: unknown): ProviderWallet | null {
  if (!raw || typeof raw !== 'object') return null;
  const c = raw as Partial<ProviderWallet>;
  if (typeof c.account !== 'string' || !c.account) return null;
  if (typeof c.name !== 'string' || !c.name) return null;
  if (typeof c.walletId !== 'string' || !c.walletId.trim()) return null;
  if (typeof c.walletLabel !== 'string' || !c.walletLabel.trim()) return null;
  if (typeof c.availableMicroUsd !== 'number' || !Number.isFinite(c.availableMicroUsd)) return null;
  if (typeof c.balanceMicroUsd !== 'number' || !Number.isFinite(c.balanceMicroUsd)) return null;
  if (typeof c.billingRail !== 'string' || !c.billingRail.trim()) return null;
  const billingRail: ProviderWalletBillingRail = VALID_RAILS.has(
    c.billingRail as ProviderWalletBillingRail,
  )
    ? (c.billingRail as ProviderWalletBillingRail)
    : 'unknown';
  const minTopupUsd =
    typeof c.minTopupUsd === 'number' && Number.isFinite(c.minTopupUsd) && c.minTopupUsd >= 1
      ? Math.floor(c.minTopupUsd)
      : 10;
  const hasSavedCard = !!c.hasSavedCard;
  return {
    account: c.account,
    name: c.name,
    signIn: typeof c.signIn === 'number' ? c.signIn : 0,
    walletId: c.walletId.trim(),
    walletLabel: c.walletLabel.trim(),
    isTeam: !!c.isTeam,
    balanceMicroUsd: c.balanceMicroUsd,
    creditLimitMicroUsd:
      typeof c.creditLimitMicroUsd === 'number' && Number.isFinite(c.creditLimitMicroUsd)
        ? c.creditLimitMicroUsd
        : 0,
    heldMicroUsd:
      typeof c.heldMicroUsd === 'number' && Number.isFinite(c.heldMicroUsd) ? c.heldMicroUsd : 0,
    availableMicroUsd: c.availableMicroUsd,
    lowBalance: !!c.lowBalance,
    canTopUp: !!c.canTopUp,
    billingRail,
    hasSavedCard,
    cardSummary: hasSavedCard ? sanitizeCard(c.cardSummary) : null,
    minTopupUsd,
    billingUrl: isSafeHttpsUrl(c.billingUrl) ? c.billingUrl.trim() : null,
  };
}

function asRead(answer: unknown): ProviderWalletsList {
  const read = answer as Partial<ProviderWalletsList> | undefined;
  const accounts = Array.isArray(read?.accounts)
    ? read.accounts.filter((item): item is string => typeof item === 'string')
    : [];
  const wallets = Array.isArray(read?.wallets)
    ? read.wallets.map(sanitizeWallet).filter((item): item is ProviderWallet => item !== null)
    : [];
  const transient: Record<string, number> = {};
  if (read?.transient && typeof read.transient === 'object' && !Array.isArray(read.transient)) {
    for (const [account, signIn] of Object.entries(read.transient)) {
      if (typeof signIn === 'number' && Number.isFinite(signIn)) {
        transient[account] = signIn;
      }
    }
  }
  return { accounts, wallets, transient };
}

function acceptRead(read: ProviderWalletsList) {
  const configured = new Set(read.accounts);
  configuredAccounts.clear();
  for (const account of configured) configuredAccounts.add(account);
  const seen = new Set<string>();
  const transient = read.transient ?? {};
  for (const incoming of read.wallets) {
    if (!configured.has(incoming.account)) continue;
    if (incoming.signIn > 0) seenSignIn.set(incoming.account, incoming.signIn);
    byAccount.set(incoming.account, incoming);
    seen.add(incoming.account);
  }
  for (const [account, signIn] of Object.entries(transient)) {
    if (configured.has(account) && signIn > 0) seenSignIn.set(account, signIn);
  }
  for (const [account, held] of [...byAccount.entries()]) {
    if (!configured.has(account)) {
      byAccount.delete(account);
      continue;
    }
    if (seen.has(account)) continue;
    if (transient[account] === held.signIn) continue;
    byAccount.delete(account);
  }
  // Pending saved-card payment identities are keyed strictly by `(account, walletId)`
  // and are NEVER cleared on sign-out, reauthentication, wallet 404, or epoch changes
  // because payment deduplication on the server is keyed by `(wallet, request_id)`.
  lastRefreshedAt = Date.now();
  publish();
}

function invalidateWalletCache() {
  generation++;
  if (byAccount.size > 0) {
    byAccount.clear();
    publish();
  }
}

function invalidateSignIn(account?: string) {
  generation++;
  if (account) {
    if (byAccount.delete(account)) publish();
  } else if (byAccount.size > 0) {
    byAccount.clear();
    publish();
  }
}

type SignInEvent = {
  account?: unknown;
  signIn?: unknown;
  ready?: unknown;
} | null;

function handleSignInEvent(payload: SignInEvent) {
  const account = typeof payload?.account === 'string' ? payload.account : undefined;
  const signIn = typeof payload?.signIn === 'number' ? payload.signIn : undefined;
  const ready = typeof payload?.ready === 'boolean' ? payload.ready : undefined;
  // Ignore sign-in notifications for non-wallet accounts once we know which
  // accounts declare `[wallet]` (new wallet providers arrive via `river-pilot-config`).
  if (current !== undefined && account && !configuredAccounts.has(account)) {
    return;
  }
  if (account && ready === true && signIn !== undefined) {
    const held = byAccount.get(account);
    if (seenSignIn.get(account) === signIn || (held && held.signIn === signIn)) {
      seenSignIn.set(account, signIn);
      return;
    }
    seenSignIn.set(account, signIn);
    invalidateSignIn(account);
    void refreshProviderWallets(true);
    return;
  }
  if (account) seenSignIn.delete(account);
  else seenSignIn.clear();
  invalidateSignIn(account);
  void refreshProviderWallets(true);
}

/**
 * Fetches current provider wallet snapshots from the host, deduplicated in flight.
 * Pass `force = true` after top-ups or user refresh clicks to use `refresh_provider_wallets`.
 */
export function refreshProviderWallets(force = false): Promise<void> {
  if (loading) {
    pendingAgain = true;
    pendingForce = pendingForce || force;
    return loading;
  }
  let useForce = force;
  loading = (async () => {
    try {
      do {
        pendingAgain = false;
        const method = useForce ? 'refresh_provider_wallets' : 'provider_wallets';
        useForce = false;
        const readGen = generation;
        try {
          const answer = await backend<unknown>(method, {});
          if (readGen === generation) {
            acceptRead(asRead(answer));
          } else {
            pendingAgain = true;
          }
        } catch (error) {
          if (readGen !== generation) {
            pendingAgain = true;
            continue;
          }
          if (/Unknown backend operation/.test(String(error))) {
            configuredAccounts.clear();
            byAccount.clear();
            publish();
          } else {
            console.debug(`${method} skipped:`, error);
            if (!current) publish();
          }
        }
        if (pendingAgain && pendingForce) {
          useForce = true;
          pendingForce = false;
        }
      } while (pendingAgain);
    } finally {
      loading = undefined;
    }
  })();
  return loading;
}

/** Initiates a 1-click saved-card credit top-up through the host daemon. */
export async function topUpProviderWalletSavedCard(
  account: string,
  amountCents: number,
  requestId: string = crypto.randomUUID(),
): Promise<SavedCardTopupView> {
  return backend<SavedCardTopupView>('top_up_provider_wallet_saved_card', {
    account,
    amountCents,
    requestId,
  });
}

/** Polls the status of a pending / 3DS saved-card top-up payment. */
export async function pollProviderWalletSavedCard(
  account: string,
  paymentId: string,
): Promise<SavedCardTopupView> {
  return backend<SavedCardTopupView>('poll_provider_wallet_saved_card', {
    account,
    paymentId,
  });
}

/** Creates a browser Stripe Checkout top-up session and returns a validated https URL. */
export async function createProviderWalletCheckout(
  account: string,
  amountCents: number,
): Promise<CheckoutTopupView> {
  const view = await backend<CheckoutTopupView>('create_provider_wallet_checkout', {
    account,
    amountCents,
  });
  if (!isSafeHttpsUrl(view?.checkoutUrl)) {
    throw new Error('Provider returned an unsafe or invalid checkout URL.');
  }
  return view;
}

/** Atomically ensures a built-in OAuth `[wallet]` preset is configured on the host daemon. */
export async function ensureWalletPreset(
  preset: string,
): Promise<{ account: string; providerId: string; added: boolean }> {
  return backend('ensure_wallet_preset', { preset });
}

/** Switches a thread privately onto a wallet provider, sets `privacyLocked`, and resumes it. */
export async function overflowThreadToWallet(
  threadId: string,
  model?: string,
  providerId?: string,
): Promise<{ thread: Thread; model: string; resumed: boolean }> {
  return backend('overflow_thread_to_wallet', {
    threadId,
    ...(model ? { model } : {}),
    ...(providerId ? { providerId } : {}),
  });
}

function scheduleTurnRefresh() {
  if (turnTimer !== undefined) clearTimeout(turnTimer);
  turnTimer = setTimeout(() => {
    turnTimer = undefined;
    if (watching) void refreshProviderWallets();
  }, TURN_DEBOUNCE_MS);
}

function isLocalThread(thread: Pick<Thread, 'host'> | undefined): boolean {
  const self = selfHostId();
  return !thread?.host || !self || thread.host === self;
}

function seedThreadStates() {
  threadStates.clear();
  for (const [id, thread] of rowsStore.get().threads) {
    if (isLocalThread(thread)) {
      threadStates.set(id, { status: thread.status });
    }
  }
}

function shouldRefreshFromRows(changes: Changes): boolean {
  if (changes.everything) {
    seedThreadStates();
    configuredAccounts.clear();
    seenSignIn.clear();
    // Preserve pending saved-card payment identities across reconnect / row-store
    // resynchronization; `acceptRead` reconciles them against the real sign-in epoch.
    invalidateWalletCache();
    return true;
  }
  for (const id of changes.deletedThreads) threadStates.delete(id);
  let refresh = false;
  if (changes.keys?.has('threads')) {
    for (const thread of changes.threads) {
      if (!isLocalThread(thread)) continue;
      const prev = threadStates.get(thread.id);
      if (
        (thread.status === 'failed' && prev?.status !== 'failed') ||
        (thread.status === 'idle' && prev !== undefined && prev.status !== 'idle')
      ) {
        refresh = true;
      }
      threadStates.set(thread.id, { status: thread.status });
    }
  }
  if (!refresh && changes.keys?.has('events')) {
    const threads = rowsStore.get().threads;
    refresh = changes.events.some(
      ({ threadId, body }) =>
        isLocalThread(threads.get(threadId)) && body.kind === 'usage' && body.estimated === false,
    );
  }
  return refresh;
}

let watching:
  | {
      users: number;
      stops: Promise<() => void>[];
      stopRows: () => void;
      poll: ReturnType<typeof setInterval>;
      onVisibility?: () => void;
    }
  | undefined;

function watchWallets() {
  if (!watching) {
    seedThreadStates();
    const onSignIn = listen<SignInEvent>('river-pilot-sign-in', ({ payload }) => {
      handleSignInEvent(payload);
    });
    const onConfig = listen('river-pilot-config', () => void refreshProviderWallets());
    const stopRows = rowsStore.onChanges((changes) => {
      if (shouldRefreshFromRows(changes)) scheduleTurnRefresh();
    });
    onSignIn.catch((error: unknown) =>
      console.debug('provider_wallets sign-in listen failed:', error),
    );
    onConfig.catch((error: unknown) =>
      console.debug('provider_wallets config listen failed:', error),
    );
    const poll = setInterval(() => {
      if (typeof document === 'undefined' || document.visibilityState !== 'hidden') {
        void refreshProviderWallets();
      }
    }, POLL_MS);
    const onVisibility =
      typeof document !== 'undefined'
        ? () => {
            if (
              document.visibilityState === 'visible' &&
              Date.now() - lastRefreshedAt >= VISIBILITY_STALE_MS
            ) {
              void refreshProviderWallets();
            }
          }
        : undefined;
    if (onVisibility) document.addEventListener('visibilitychange', onVisibility);
    watching = {
      users: 0,
      stops: [onSignIn, onConfig],
      stopRows,
      poll,
      onVisibility,
    };
    void refreshProviderWallets();
  }
  watching.users += 1;
  return () => {
    if (!watching) return;
    watching.users -= 1;
    if (watching.users > 0) return;
    const active = watching;
    watching = undefined;
    clearInterval(active.poll);
    if (turnTimer !== undefined) {
      clearTimeout(turnTimer);
      turnTimer = undefined;
    }
    if (active.onVisibility) {
      document.removeEventListener('visibilitychange', active.onVisibility);
    }
    active.stopRows();
    for (const stop of active.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
  };
}

/** Reads the latest cached provider wallets without starting a watcher or RPC. */
export function useWalletSnapshot(): ProviderWallet[] | undefined {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** Subscribes to all providers' wallets, starting background refresh while mounted. */
export function useProviderWallets(): ProviderWallet[] | undefined {
  const value = useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(watchWallets, []);
  return value;
}

/** Pay-as-you-go wallet for one configured sign-in account, when available. */
export function useAccountWallet(account: string | undefined): ProviderWallet | undefined {
  const all = useProviderWallets();
  if (!account || !all) return undefined;
  return all.find((entry) => entry.account === account);
}

/** Snapshot of current wallets synchronously (for imperatively checking after refresh). */
export function currentAccountWallet(account: string): ProviderWallet | undefined {
  return byAccount.get(account);
}

/** Simulates a full window reload: resets all in-memory wallet module state and re-hydrates persisted pending charges from localStorage. */
export function simulateReloadPendingChargesForTest() {
  if (watching) {
    const active = watching;
    watching = undefined;
    clearInterval(active.poll);
    if (active.onVisibility) {
      document.removeEventListener('visibilitychange', active.onVisibility);
    }
    active.stopRows();
    for (const stop of active.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
  }
  if (turnTimer !== undefined) {
    clearTimeout(turnTimer);
    turnTimer = undefined;
  }
  byAccount.clear();
  pendingCharges.clear();
  pendingChargeListeners.clear();
  configuredAccounts.clear();
  seenSignIn.clear();
  threadStates.clear();
  current = undefined;
  loading = undefined;
  pendingAgain = false;
  pendingForce = false;
  generation = 0;
  lastRefreshedAt = 0;
  listeners.clear();
  loadPersistedPendingCharges();
}

/** Resets module state between unit tests. */
export function resetProviderWalletsForTest() {
  if (watching) {
    const active = watching;
    watching = undefined;
    clearInterval(active.poll);
    if (active.onVisibility) {
      document.removeEventListener('visibilitychange', active.onVisibility);
    }
    active.stopRows();
    for (const stop of active.stops) void stop.then((unlisten) => unlisten()).catch(() => {});
  }
  if (turnTimer !== undefined) {
    clearTimeout(turnTimer);
    turnTimer = undefined;
  }
  byAccount.clear();
  pendingCharges.clear();
  try {
    globalThis.localStorage?.removeItem(PENDING_CHARGES_STORAGE_KEY);
  } catch {
    // Ignore unavailable storage.
  }
  pendingChargeListeners.clear();
  configuredAccounts.clear();
  seenSignIn.clear();
  threadStates.clear();
  current = undefined;
  loading = undefined;
  pendingAgain = false;
  pendingForce = false;
  generation = 0;
  lastRefreshedAt = 0;
  listeners.clear();
}
