import { useEffect, useState } from 'react';
import type { ModelOffer, ModelOption } from './types';

/** What the model picker shows of a model's offer. */
export interface OfferView {
  /** The service's own badge, or what marks the model where it gives none. */
  badge?: string;
  /** What its row says beside its name. */
  note: string;
  /** All of it: the row's tooltip, and the side's line. */
  details: string;
}

const BILLING: Record<ModelOffer['billingMode'], { note?: string; details?: string }> = {
  included: {},
  included_with_payg: { details: 'Included in your plan, then pay as you go' },
  payg: { note: 'Pay as you go', details: 'Pay as you go' },
};

const DAY = 86_400_000;

/** `Ends Jan 28`: the last day it runs, here, with its year once that could be another. */
function endsOn(endsAt: number, now: number): string {
  const date = new Date(endsAt - 1).toLocaleDateString(undefined, {
    month: 'short',
    day: 'numeric',
    ...(endsAt - now > 300 * DAY && { year: 'numeric' }),
  });
  return `Ends ${date}`;
}

/**
 * `offer` as the picker words it at `now`. Nothing for a model with none, for
 * a promotion that has ended, whose terms the next listing gives, or for a
 * billing mode this build does not know, as a newer linked host's may be.
 * Never an amount: only the service's own words and these.
 */
export function offerView(
  offer: ModelOffer | null | undefined,
  now: number,
): OfferView | undefined {
  const billing = offer && Object.hasOwn(BILLING, offer.billingMode) && BILLING[offer.billingMode];
  if (!offer || !billing) return undefined;
  const { badge, offerLabel, promoEndsAtMs, isFree, isPromo } = offer;
  // Past, or beyond what a date can hold.
  if (promoEndsAtMs !== undefined && !(promoEndsAtMs > now && promoEndsAtMs < 8.64e15))
    return undefined;
  const ends = promoEndsAtMs !== undefined && endsOn(promoEndsAtMs, now);
  const join = (...parts: (string | false | undefined)[]) => parts.filter(Boolean).join(' · ');
  const same = (a?: string, b?: string) => a?.trim().toLowerCase() === b?.toLowerCase();
  return {
    badge: badge ?? (isPromo ? 'Promo' : isFree ? 'Free' : undefined),
    // The badge stands beside it: what the service's own badge says is not said again.
    note: join(ends, !isFree && !same(badge, billing.note) && billing.note),
    details: join(
      offerLabel,
      ends,
      offer.requiresTraceSharing && 'Requires data sharing',
      !isFree && !same(offerLabel, billing.details) && billing.details,
    ),
  };
}

/**
 * Whether a model costs nothing to use at `now`: its service badges it Free, or a sign-in's
 * offer lists it (`listed`) and its own terms are not paid, unknown or expired. `isFree` only
 * says that its use counts toward no limit: a free model may lack it.
 */
export function isFreeModel(
  offer: ModelOffer | null | undefined,
  listed: boolean,
  now: number,
): boolean {
  const view = offerView(offer, now);
  if (view?.badge === 'Free') return true;
  if (!listed) return false;
  return offer === undefined || (!!view && (offer?.isFree || offer?.billingMode !== 'payg'));
}

/**
 * The time to read `models`' offers at, which moves on once a promotion among them has ended, so
 * what shows an offer drops it then without anything else changing. Looked at as
 * a list arrives and each half minute, which also holds over a computer's sleep.
 */
export function useOfferTime(models: readonly ModelOption[] | undefined): number {
  const [now, setNow] = useState(() => Date.now());
  const timed = models?.some((model) => model.offer?.promoEndsAtMs);
  useEffect(() => {
    if (!timed) return;
    const look = () =>
      setNow((was) => {
        const at = Date.now();
        const ended = models?.some(({ offer }) => {
          const ends = offer?.promoEndsAtMs;
          return ends !== undefined && ends > was && ends <= at;
        });
        return ended ? at : was;
      });
    look();
    const timer = setInterval(look, 30_000);
    return () => clearInterval(timer);
  }, [timed, models]);
  return now;
}
