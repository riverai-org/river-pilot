import { useContext, useEffect, useState } from 'react';
import { backend } from './api';
import { DaemonCapabilities } from './hooks';
import type { Offer, ProviderPreset } from './types';

/**
 * Whether each preset's launch offer shows now, as its service said (`provider_offer`,
 * crates/core/src/launch_offer.rs): asked once a window, the first time setup shows the preset,
 * so the answer holds from step to step. An offer that names no `url` is the preset's own and
 * always shows; one that does shows only once its service has said it does, never while it is
 * asked or when the asking fails. A daemon without the `provider_offer` capability shows none:
 * its presets predate `url`, so an offer its service has turned off would show from it.
 */
type Answer = { shown: boolean; models?: string[] };
const said = new Map<string, Answer>();
const asking = new Map<string, Promise<void>>();

function ask(preset: string): Promise<void> {
  let asked = asking.get(preset);
  if (!asked) {
    asked = backend<Answer>('provider_offer', { preset })
      .catch((error: unknown) => {
        console.debug('provider_offer failed:', error);
        return { shown: false };
      })
      .then((answer) => void said.set(preset, answer));
    asking.set(preset, asked);
  }
  return asked;
}

/** `preset`'s launch offer while it shows; undefined while it does not, or is not known yet. */
function shownOffer(preset: ProviderPreset, setup = false): Offer | undefined {
  const offer = preset.offer;
  if (!offer?.url) return offer;
  const artwork = offer.liveCards ? [...(offer.cards ?? []), ...offer.liveCards] : offer.cards;
  const answer = said.get(preset.id);
  if (answer?.shown !== true) return undefined;
  // A card for a model is a promise the service has to make, and so is a model listed as
  // free: without its list, neither shows.
  if (!answer.models?.length)
    return { ...offer, cards: artwork?.filter((card) => !card.model), models: undefined };
  // The service decides which models are free. The preset only supplies display names.
  const ids = answer.models;
  // A promotion runs only while the service offers every model it names. It leads with those
  // models, shows their cards alone, and says its own words; otherwise the offer's own stand.
  const live = offer.live?.find(
    (promotion) => promotion.models.length > 0 && promotion.models.every((id) => ids.includes(id)),
  );
  const worded: Offer = {
    ...offer,
    ...(live?.tagline && { tagline: live.tagline }),
    ...(live?.serves && { serves: live.serves }),
  };
  const promoted = (id: string) => !live || live.models.includes(id);
  const names = (offer.modelNames ?? []).filter((model) => promoted(model.id));
  const named = names.filter((model) => ids.includes(model.id));
  const cards = artwork?.filter(
    (card) => !card.model || (ids.includes(card.model) && promoted(card.model)),
  );
  // A live promotion follows the plan's order. The standing offer keeps its preset lead.
  if (live) {
    named.sort((a, b) => ids.indexOf(a.id) - ids.indexOf(b.id));
    const rank = (model?: string) => (model ? ids.indexOf(model) : -1);
    cards?.sort((a, b) => rank(a.model) - rank(b.model));
  }
  const models = named.map((model) => ({ name: model.name, free: true }));
  const [lead] = live ? named : names;
  if (!lead || !ids.includes(lead.id)) return { ...worded, cards, models };
  const title = `Free ${lead.name}`;
  // Every model offered that the preset can name, the lead first: two, or three.
  const headline = [
    title,
    ...named.filter((model) => model.id !== lead.id).map((model) => `+ ${model.name}`),
  ];
  return { ...worded, title: setup ? headline.join(' ') : title, headline, cards, models };
}

/**
 * What setup's sign-in card for `preset` shows: its offer while it shows, else the card the
 * offer gives for while it is off (or not known yet): the same colours and button, its own
 * words, no badge or models. Undefined for neither, when the sign-in is a plain button.
 */
function cardOffer(preset: ProviderPreset): Offer | undefined {
  const shown = shownOffer(preset, true);
  if (shown) return shown;
  const offer = preset.offer;
  if (!offer?.off) return undefined;
  return { ...offer, badge: '', title: offer.off.title, text: offer.off.text, models: undefined };
}

const none = () => undefined;

/**
 * The launch offers of `presets`, read as they show: `shown`, a preset's offer while it shows,
 * and `card`, what setup's sign-in card for it shows (`cardOffer`). Asks after the offers a
 * service vouches for, and renders again as each answer comes. From a daemon without the
 * `provider_offer` capability, neither shows anything.
 */
export function useLaunchOffers(presets: readonly ProviderPreset[] | undefined): {
  shown(preset: ProviderPreset): Offer | undefined;
  card(preset: ProviderPreset): Offer | undefined;
} {
  const [, answered] = useState(0);
  const able = useContext(DaemonCapabilities).includes('provider_offer');
  const ids = able
    ? (presets ?? [])
        .filter((preset) => preset.offer?.url)
        .map((preset) => preset.id)
        .join(' ')
    : '';
  useEffect(() => {
    let mounted = true;
    for (const id of ids.split(' ').filter(Boolean)) {
      if (said.has(id)) continue;
      void ask(id).then(() => {
        if (mounted) answered((count) => count + 1);
      });
    }
    return () => {
      mounted = false;
    };
  }, [ids]);
  return able ? { shown: shownOffer, card: cardOffer } : { shown: none, card: none };
}

/** Forgets every answer, between unit tests. */
export function resetLaunchOffersForTest() {
  said.clear();
  asking.clear();
}
