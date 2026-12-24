import { useEffect, useSyncExternalStore } from 'react';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { report } from './report';
import type { SharingAnswer, SharingList, SharingOffer } from './types';

/**
 * The data sharing the host's signed-in providers offer (`provider_sharing`,
 * crates/core/src/sharing.rs), kept for every view that shows it: none until
 * the host has answered once, then the newest state of each account, read
 * again in the background whenever a sign-in changes or a view asks.
 *
 * Reads and changes may answer in any order. Each state carries the
 * account's sign-in on the host (`signIn`) and the service's `revision`,
 * which every answer it records raises: a state lower in both, in that
 * order, is older and is dropped. The newest state of each configured account is kept, shown or
 * not, until its provider is removed, so an older answer never brings back
 * what a newer one hid. A service that keeps no revision answers 0
 * throughout; then a read that began before a change here answered is
 * dropped for that account.
 */
let offers: SharingOffer[] | undefined;
const listeners = new Set<() => void>();
/** The newest state of each account, shown or not. */
const states = new Map<string, SharingOffer>();
/** The accounts the host's last read answered for, which may be shown. */
const answered = new Set<string>();
/** How many changes this window has applied, and the count after each account's last. */
let changes = 0;
const changedAt = new Map<string, number>();

/** Shows the states of the accounts answered for that are offered, or on. */
function publish() {
  offers = [...states.values()].filter(
    (offer) => answered.has(offer.account) && (offer.offered || offer.enabled),
  );
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

const snapshot = () => offers;

/**
 * Whether `incoming` may replace `held`: it is no older. A read that began
 * before this window's last change to the account (`began`, the change
 * count when it was asked) is older unless it is newer by sign-in or
 * revision.
 */
function newer(incoming: SharingOffer, held: SharingOffer | undefined, began?: number) {
  if (!held) return true;
  if (incoming.signIn !== held.signIn) return incoming.signIn > held.signIn;
  if (incoming.revision !== held.revision) return incoming.revision > held.revision;
  return began === undefined || (changedAt.get(incoming.account) ?? 0) <= began;
}

/**
 * The host's read, asked when the change count was `began`: the newest state
 * of each account, and only the accounts it answered for shown. An account
 * no provider uses any more is forgotten.
 */
function acceptRead(read: SharingList, began: number) {
  const configured = new Set(read.accounts);
  for (const account of [...states.keys()])
    if (!configured.has(account)) {
      states.delete(account);
      changedAt.delete(account);
    }
  answered.clear();
  for (const incoming of read.offers) {
    if (!configured.has(incoming.account)) continue;
    answered.add(incoming.account);
    if (newer(incoming, states.get(incoming.account), began))
      states.set(incoming.account, incoming);
  }
  publish();
}

/** One account's state from a change this window made, kept unless a newer one is held. */
function acceptChange(incoming: SharingOffer) {
  changedAt.set(incoming.account, ++changes);
  if (!newer(incoming, states.get(incoming.account))) return;
  states.set(incoming.account, incoming);
  publish();
}

/** A read as the host answers it, nothing where it says nothing. */
function asRead(answer: unknown): SharingList {
  const read = answer as Partial<SharingList> | undefined;
  return {
    accounts: Array.isArray(read?.accounts) ? read.accounts : [],
    offers: Array.isArray(read?.offers) ? read.offers : [],
  };
}

let loading: Promise<void> | undefined;
let again = false;

/**
 * Asks the host for its offers, once at a time: a call while one is under
 * way asks again when it ends, so a sign-in that changed meanwhile counts.
 */
export function refreshSharing(): Promise<void> {
  if (loading) {
    again = true;
    return loading;
  }
  loading = (async () => {
    try {
      do {
        again = false;
        const began = changes;
        acceptRead(asRead(await backend<unknown>('provider_sharing', {})), began);
      } while (again);
    } catch (error) {
      // A host from before data sharing does not know the call: it offers
      // nothing. Anything else is the status bar's.
      if (!/Unknown backend operation/.test(String(error))) void report(error);
      if (!offers) publish();
    } finally {
      loading = undefined;
    }
  })();
  return loading;
}

let watching: { users: number; stop: Promise<() => void> } | undefined;

/** Reads the offers again whenever a sign-in changes, while anything shows them. */
function watchSignIns() {
  if (!watching) {
    const stop = listen('river-pilot-sign-in', () => void refreshSharing());
    stop.catch((error: unknown) => report(error));
    watching = { users: 0, stop };
    void refreshSharing();
  }
  const current = watching;
  current.users++;
  return () => {
    if (--current.users > 0) return;
    if (watching === current) watching = undefined;
    void current.stop.then((unlisten) => unlisten()).catch(() => {});
  };
}

/** The offers as last read; undefined until the host first answers. */
export function useProviderSharing(): SharingOffer[] | undefined {
  const current = useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(watchSignIns, []);
  return current;
}

/**
 * The data sharing sign-in account `account` is offered and has not turned
 * on, which its provider's models need: what the model menu asks before one
 * of them is chosen, as last read. The window's Needs-you cards keep the
 * offers read (`useProviderSharing`); none for no account.
 */
/** The offers as last read, without reading them: what the model menu marks. */
export function useSharingOffers(): SharingOffer[] | undefined {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** What the service last answered for `account`, offered or not; undefined while it is not known. */
export function useSharingState(account: string): SharingOffer | undefined {
  const state = () => (answered.has(account) ? states.get(account) : undefined);
  return useSyncExternalStore(subscribe, state, state);
}

export function useSharingToAsk(account: string | undefined): SharingOffer | undefined {
  const current = useSyncExternalStore(subscribe, snapshot, snapshot);
  return account
    ? current?.find((offer) => offer.account === account && offer.offered && !offer.enabled)
    : undefined;
}

/**
 * Turns `offer`'s data sharing on or off, as an answer to the state shown:
 * its sign-in, which the host refuses to answer for another, and its words,
 * epoch and account, which the provider refuses to answer once it holds
 * others. Resolves to whether it refused, in which case the offer now holds
 * the state it holds and the user answers again; nothing is sent again on
 * its own. Rejects when the host could not say.
 */
export async function setSharing(offer: SharingOffer, enabled: boolean): Promise<boolean> {
  const answer = await backend<SharingAnswer>('provider_sharing_set', {
    account: offer.account,
    signIn: offer.signIn,
    enabled,
    version: offer.version,
    ...(offer.epoch !== undefined && { epoch: offer.epoch }),
    ...(offer.subject !== undefined && { subject: offer.subject }),
  });
  if (answer.offer) acceptChange(answer.offer);
  else if (!answer.changed) {
    // Taken, but not read back: as answered, until the read this asks for
    // says more.
    acceptChange({ ...offer, enabled, asked: true });
    void refreshSharing();
  }
  return answer.changed;
}

const SEEN_KEY = 'river-pilot-offers-seen';
const seenListeners = new Set<() => void>();
/** The stored titles as last parsed, kept while what is stored is the same. */
let seen: { raw: string | null; titles: readonly string[] } = { raw: null, titles: [] };

function seenTitles(): readonly string[] {
  let raw: string | null;
  try {
    raw = localStorage.getItem(SEEN_KEY);
  } catch {
    return seen.titles;
  }
  if (raw === seen.raw) return seen.titles;
  let titles: string[] = [];
  try {
    const stored: unknown = JSON.parse(raw ?? '[]');
    if (Array.isArray(stored)) titles = stored.filter((t): t is string => typeof t === 'string');
  } catch {
    // Unreadable: nothing seen.
  }
  seen = { raw, titles };
  return titles;
}

/** The titles of the offers whose composer chip is gone: the model menu has opened since. */
export function useOffersSeen(): readonly string[] {
  return useSyncExternalStore(
    (listener) => {
      seenListeners.add(listener);
      return () => seenListeners.delete(listener);
    },
    seenTitles,
    seenTitles,
  );
}

/** Marks the shown offer titles (or every currently offered promotion if omitted) as seen in the model menu. */
export function seeOffers(titles?: readonly string[]) {
  const seenNow =
    titles ??
    (snapshot() ?? []).flatMap((offer) =>
      offer.offered && offer.promotion ? [offer.promotion.title] : [],
    );
  if (seenNow.length === 0) return;
  const before = seenTitles();
  if (seenNow.every((title) => before.includes(title))) return;
  const raw = JSON.stringify([...new Set([...before, ...seenNow])]);
  try {
    localStorage.setItem(SEEN_KEY, raw);
  } catch {
    // Not kept: the chip shows again next time.
  }
  for (const listener of seenListeners) listener();
}
