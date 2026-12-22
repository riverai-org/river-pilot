import { useContext, useEffect, useState } from 'react';
import { backend } from './api';
import { DaemonCapabilities } from './hooks';
import { modelParts } from './models';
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
function shownOffer(preset: ProviderPreset): Offer | undefined {
  const offer = preset.offer;
  if (!offer?.url) return offer;
  const answer = said.get(preset.id);
  if (answer?.shown !== true) return undefined;
  // A card for a model is a promise the service has to make: without its list, none shows.
  if (!answer.models?.length)
    return { ...offer, cards: offer.cards?.filter((card) => !card.model) };
  // The service decides which models are free. The preset only supplies display names.
  const ids = [...new Set(answer.models)];
  const names = ids.map(
    (id) =>
      offer.modelNames?.find((model) => model.id === id)?.name || modelParts(undefined, id).name,
  );
  const labels = new Set(names).size === names.length ? names : ids;
  const models = labels.map((name) => ({ name, free: true }));
  const [lead, second] = offer.modelNames ?? [];
  const cards = offer.cards?.filter((card) => !card.model || ids.includes(card.model));
  if (!lead || !ids.includes(lead.id)) return { ...offer, models, cards };
  const title = `Free ${lead.name}`;
  const headline = second && ids.includes(second.id) ? [title, `+ ${second.name}`] : [title];
  return { ...offer, title, headline, models, cards };
}

/**
 * What setup's sign-in card for `preset` shows: its offer while it shows, else the card the
 * offer gives for while it is off (or not known yet): the same colours and button, its own
 * words, no badge or models. Undefined for neither, when the sign-in is a plain button.
 */
function cardOffer(preset: ProviderPreset): Offer | undefined {
  const shown = shownOffer(preset);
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
