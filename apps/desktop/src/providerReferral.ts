import { useContext, useEffect, useSyncExternalStore } from 'react';
import { backend } from './api';
import { DaemonCapabilities } from './hooks';
import { refreshProviderLimits } from './providerLimits';
import { createProviderStore, parseAccountsList, parseTransientMap } from './providerWatch';
import type { ProviderReferral, ReferralRefusal } from './types';

/**
 * The invites the host's signed-in accounts have (`provider_referral`,
 * crates/core/src/provider_referral.rs), kept for every view that shows one: the composer's
 * chip, the card a reached limit shows, the status bar's usage limits and Settings.
 *
 * The service decides whether an account has an invite at all, and every number shown comes
 * from its answer. An account with none (the service says it is off, or has no such route), a
 * host that does not know the call, and a daemon without the `provider_referral` capability
 * all show nothing. While the service cannot be reached, the invite already read for the same
 * sign-in stays.
 */
const POLL_MS = 10 * 60_000;
const VISIBILITY_STALE_MS = 5 * 60_000;

const count = (value: unknown) =>
  typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : undefined;

/** An invite as the host answered it; none for anything that does not read as one. */
function sanitize(raw: unknown): ProviderReferral | null {
  if (!raw || typeof raw !== 'object') return null;
  const entry = raw as Record<string, unknown>;
  const reward = entry.reward as Record<string, unknown> | null | undefined;
  const bonus = entry.bonus as Record<string, unknown> | null | undefined;
  const joined = count(entry.joined);
  const pending = count(entry.pending);
  const cap = count(entry.cap);
  const percent = count(reward?.percent);
  const days = count(reward?.days);
  if (
    typeof entry.account !== 'string' ||
    typeof entry.name !== 'string' ||
    typeof entry.signIn !== 'number' ||
    typeof entry.url !== 'string' ||
    !entry.url.startsWith('https://') ||
    typeof entry.code !== 'string' ||
    !entry.code ||
    joined === undefined ||
    pending === undefined ||
    !cap ||
    !percent ||
    !days
  )
    return null;
  const bonusPercent = count(bonus?.percent);
  const expiresAt = typeof bonus?.expiresAt === 'string' ? bonus.expiresAt : undefined;
  return {
    account: entry.account,
    name: entry.name,
    signIn: entry.signIn,
    url: entry.url,
    code: entry.code,
    joined,
    pending,
    cap,
    reward: { percent, days },
    inviterRewarded: entry.inviterRewarded === true,
    ...(bonusPercent &&
      expiresAt &&
      Number.isFinite(Date.parse(expiresAt)) && {
        bonus: { percent: bonusPercent, expiresAt },
      }),
    canClaim: entry.canClaim === true,
  };
}

const store = createProviderStore<ProviderReferral>({
  label: 'provider_referral',
  method: 'provider_referral',
  requireWatching: true,
  clearOnStop: true,
  listenResync: true,
  pollMs: POLL_MS,
  visibilityStaleMs: VISIBILITY_STALE_MS,
  parseRead(answer) {
    const read = answer as { accounts?: unknown; referrals?: unknown; transient?: unknown } | null;
    return {
      accounts: parseAccountsList(read?.accounts),
      entries: Array.isArray(read?.referrals)
        ? read.referrals.map(sanitize).filter((item): item is ProviderReferral => item !== null)
        : [],
      transient: parseTransientMap(read?.transient),
    };
  },
});

/** Reads the invites again. */
export function refreshProviderReferrals(): Promise<void> {
  return store.refresh(true);
}

/**
 * Every signed-in account's invite, read in the background while mounted. Undefined until the
 * host first answers, and always from a daemon without the `provider_referral` capability,
 * which is never asked.
 */
export function useProviderReferrals(): ProviderReferral[] | undefined {
  const able = useContext(DaemonCapabilities).includes('provider_referral');
  const value = useSyncExternalStore(store.subscribe, store.snapshot, store.snapshot);
  useEffect(() => (able ? store.watch() : undefined), [able]);
  return able ? value : undefined;
}

/** `account`'s invite; with no account, the first there is. */
export function useReferral(account?: string | null): ProviderReferral | undefined {
  const referrals = useProviderReferrals();
  return account ? referrals?.find((entry) => entry.account === account) : referrals?.[0];
}

/** Clears module state between unit tests. */
export function resetProviderReferralsForTest() {
  store.resetForTest();
  dismissedHere = false;
  for (const listener of dismissListeners) listener();
}

const REFUSALS: readonly string[] = [
  'invalid_code',
  'not_eligible',
  'already_referred',
  'self_referral',
];

/**
 * Enters a friend's `code` for the account `referral` belongs to. Resolves to nothing when the
 * service took it, to its reason when it refused the code, and to `'failed'` when it could not
 * be asked: the form says which, so nothing is reported.
 */
export async function claimReferral(
  referral: ProviderReferral,
  code: string,
): Promise<ReferralRefusal | 'failed' | undefined> {
  let answer: { referral?: unknown; error?: unknown } | undefined;
  try {
    answer = await backend('provider_referral_claim', {
      account: referral.account,
      signIn: referral.signIn,
      code,
    });
  } catch (error) {
    console.debug('provider_referral_claim failed:', error);
    return 'failed';
  }
  if (typeof answer?.error === 'string')
    return REFUSALS.includes(answer.error) ? (answer.error as ReferralRefusal) : 'failed';
  const taken = sanitize(answer?.referral);
  // Shown as the service answered it, then read again: the code may have changed the limits too.
  void store.reread(referral.account, referral.signIn, (held) =>
    taken?.account === held.account && taken.signIn === held.signIn ? taken : held,
  );
  void refreshProviderLimits(true);
  return undefined;
}

/** What one invite gives, as "+50% usage for 30 days". */
export function rewardText({ reward }: Pick<ProviderReferral, 'reward'>): string {
  return `+${reward.percent}% usage for ${reward.days} ${reward.days === 1 ? 'day' : 'days'}`;
}

/** What sharing the link does, for whoever gets something from it. */
export function referralPitch(referral: ProviderReferral): string {
  const reward = rewardText(referral);
  if (!referral.inviterRewarded)
    return `Share your link. When a friend signs up and starts using River Pilot, they get ${reward}.`;
  const stacks = referral.cap > 1 ? ` Bonuses stack for up to ${referral.cap} friends.` : '';
  return `Share your link. When a friend signs up and starts using River Pilot, you both get ${reward}.${stacks}`;
}

/**
 * Whether the account can still invite someone. Once as many friends count as may, paid account
 * or not, the service refuses its link for good, so nothing offers it.
 */
export function canInvite(referral: ProviderReferral): boolean {
  return referral.joined < referral.cap;
}

/** The code in what was `entered`: a code as it is, or an invite link, whose path ends in one. */
export function enteredCode(entered: string): string {
  const [path] = entered.trim().split(/[?#]/);
  return path.replace(/\/+$/, '').split('/').at(-1) ?? '';
}

/**
 * How many friends joined, and how many more signed up and may yet count: none once the account
 * has used all its invites.
 */
export function referralProgress(referral: ProviderReferral): string {
  const friends = (n: number) => (n === 1 ? 'friend' : 'friends');
  const joined = referral.inviterRewarded
    ? `${Math.min(referral.joined, referral.cap)} of ${referral.cap} friends joined`
    : `${referral.joined} ${friends(referral.joined)} joined`;
  return referral.pending > 0 && canInvite(referral)
    ? `${joined} · ${referral.pending} pending`
    : joined;
}

const DAY_MS = 24 * 60 * 60_000;

/** The bonus held at `now`, as "+100% usage" and "24 days left"; none once it has ended. */
export function activeBonus(
  referral: ProviderReferral,
  now: number,
): { amount: string; left: string } | undefined {
  const bonus = referral.bonus;
  if (!bonus) return undefined;
  const remaining = Date.parse(bonus.expiresAt) - now;
  if (!(remaining > 0)) return undefined;
  const days = Math.ceil(remaining / DAY_MS);
  return {
    amount: `+${bonus.percent}% usage`,
    left: days === 1 ? 'ends today' : `${days} days left`,
  };
}

/** Set once the user has hidden the composer's invite chip. */
export const REFERRAL_DISMISSED_KEY = 'river-pilot-referral-dismissed';
const dismissListeners = new Set<() => void>();
/** Hidden in this window, should its storage refuse the write. */
let dismissedHere = false;

function dismissed(): boolean {
  if (dismissedHere) return true;
  try {
    return localStorage.getItem(REFERRAL_DISMISSED_KEY) !== null;
  } catch {
    return false;
  }
}

/** Hides the composer's invite chip. The invite stays in the usage limits and in Settings. */
export function dismissReferralChip() {
  dismissedHere = true;
  try {
    localStorage.setItem(REFERRAL_DISMISSED_KEY, '1');
  } catch {
    // Not kept: hidden in this window only.
  }
  for (const listener of dismissListeners) listener();
}

/** Whether the composer's invite chip was hidden. */
export function useReferralChipDismissed(): boolean {
  return useSyncExternalStore(
    (listener) => {
      dismissListeners.add(listener);
      return () => dismissListeners.delete(listener);
    },
    dismissed,
    dismissed,
  );
}
