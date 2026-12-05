import { useRef, useState } from 'react';
import type { ProviderConfig } from './types';

/**
 * Whether the host shows `saved` back as `shown`: the same providers in the
 * same order, a key it stores read as `token`.
 */
export function sameProviders(saved: readonly ProviderConfig[], shown: readonly ProviderConfig[]) {
  const key = (provider: ProviderConfig) =>
    JSON.stringify([
      provider.id,
      provider.name ?? '',
      provider.preset ?? '',
      provider.api,
      provider.baseUrl,
      provider.credential.startsWith('token') ? 'token' : provider.credential,
    ]);
  return (
    saved.length === shown.length && saved.every((provider, at) => key(provider) === key(shown[at]))
  );
}

/** `providers` as the host shows them back: a stored key only as `token`, never the key. */
export function withoutKeys(providers: readonly ProviderConfig[]): ProviderConfig[] {
  return providers.map((provider) =>
    provider.credential.startsWith('token:') ? { ...provider, credential: 'token' } : provider,
  );
}

/** One provider list Settings asked the host to save, numbered in the order asked. */
interface Save {
  seq: number;
  list: ProviderConfig[];
  /** The host answered that it saved it. */
  done: boolean;
}

interface Echo {
  /** The host's list this state was worked out for. */
  shown: readonly ProviderConfig[];
  saves: Save[];
  /** The save the host's list is, by number; 0 for none. */
  current: number;
}

/** How many saves are kept to tell a late echo of an older one from a change made elsewhere. */
const KEPT = 32;

/**
 * The provider lists Settings asked the host to save, which it may not show
 * back yet. Until it shows the latest saved, the list goes on from that one,
 * so an add or a removal right after another never starts from an older
 * list:
 *
 * - Each save is numbered as it is asked for, so the latest asked wins
 *   whatever order the answers come back in.
 * - The host showing one of them, answered or not yet (the host shows a
 *   change before it answers), is at that one; a later saved one still
 *   shows over it, as the latest does over a late echo of an older one.
 * - The host showing none of them changed it otherwise: what it shows wins,
 *   and an answer to a save asked before that comes too late to count.
 *
 * What it keeps holds no key: a saved key reads as `token`, as the host
 * shows it.
 */
export function useProviderEcho(shown: ProviderConfig[]) {
  const [echo, setEcho] = useState<Echo>({ shown, saves: [], current: 0 });
  const asked = useRef(0);
  let state = echo;
  if (echo.shown !== shown) {
    const match = echo.saves.findLast((save) => sameProviders(save.list, shown));
    state = match ? { ...echo, shown, current: match.seq } : { shown, saves: [], current: 0 };
    setEcho(state);
  }
  const latest = state.saves.findLast((save) => save.done);
  return {
    /** The latest list saved here that the host does not show yet. */
    pending: latest && latest.seq > state.current ? latest.list : undefined,
    /** Numbers a save of `list` as it is asked for, and keeps it to know its echo. */
    ask: (list: ProviderConfig[]) => {
      const seq = ++asked.current;
      setEcho((current) => ({
        ...current,
        saves: [...current.saves, { seq, list: withoutKeys(list), done: false }].slice(-KEPT),
      }));
      return seq;
    },
    /** The save numbered `seq` answered: saved, or not. */
    answered: (seq: number, saved: boolean) =>
      setEcho((current) => ({
        ...current,
        // One no longer kept was overtaken by a change made elsewhere.
        saves: current.saves.flatMap((save) =>
          save.seq !== seq ? [save] : saved ? [{ ...save, done: true }] : [],
        ),
      })),
  };
}
