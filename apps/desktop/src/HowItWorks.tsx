import {
  createContext,
  useContext,
  useId,
  useState,
  type CSSProperties,
  type ReactNode,
} from 'react';
import { PresetGallery } from './AddProvider';
import { useLaunchOffers } from './launchOffer';
import { useAddable } from './ProviderSettings';
import type { Offer, ProviderPreset } from './types';

/**
 * The presets the host offers, for the slide that shows those that can be added here; none
 * until the host has said, and the slide waits for them.
 */
export const SetupPresets = createContext<ProviderPreset[] | undefined>(undefined);

interface Slide {
  title: string;
  text: string;
  picture: ReactNode;
  /** Words in a picture that the caption doesn't repeat. */
  description?: string;
  /** What is behind the picture's subject, where that is not the conversation's own ground. */
  ground?: 'sidebar' | 'sheet' | 'promo';
}

/**
 * A picture of the window, by its place among the four. Each built-in theme has them taken in
 * its own dark and its own light, the four one under another in one sheet (`setup/`), and the
 * stylesheet shows the one the window wears (firstrun.css): the pictures change with the theme.
 */
const taken = (shot: number) => <span className="how-taken" data-shot={shot} />;

/**
 * What a new user gets from River Pilot, each with a picture of the window itself: a team
 * pretraining a code model, taken from the UI lab's `setup-warp`, `setup-history`,
 * `setup-inbox` and `setup-prs` scenes in every built-in theme, dark and light, at 520 by 340
 * points (twice that in pixels). Its subject sits 20 points inside the frame at the top and the sides (a
 * card with a border of its own, 14) and runs off the bottom, where every picture fades out.
 */
const SLIDES: Slide[] = [
  {
    title: 'Run many agents at once',
    text: 'Give each task its own thread. They all work side by side.',
    picture: taken(0),
    ground: 'sidebar',
  },
  {
    title: 'They keep working while you’re away',
    text: 'Agents run in the background. Close the window and come back to the results.',
    picture: taken(1),
  },
  {
    title: 'Only what needs you reaches you',
    text: 'Questions, approvals and pull requests to merge wait in one list.',
    picture: taken(2),
  },
  {
    title: 'Every change comes back as a pull request',
    text: 'Each thread works on its own branch and follows its PR through the checks.',
    picture: taken(3),
  },
];

/**
 * The slide about models: the account this build offers at first run, by its own name, or any
 * provider. Its picture is no photograph: it is "Add provider"'s own list, as it stands here,
 * with nothing to choose.
 */
function providersSlide(presets: readonly ProviderPreset[]): Slide {
  const account = presets.find((preset) => preset.firstRun && preset.signIn)?.name;
  const keyed = presets
    .filter((preset) => preset.connect === 'key')
    .slice(0, 3)
    .map((preset) => preset.name);
  const own = keyed.length
    ? `add your own key for ${keyed.join(', ')} and more`
    : 'add a provider of your own';
  const local = presets.some((preset) => preset.connect === 'local');
  return {
    title: account ? `Use ${account} or any provider` : 'Use any provider',
    text: account
      ? `Sign in to ${account}, or ${own}.`
      : `${own[0].toUpperCase()}${own.slice(1)}${local ? ', or run a local model' : ''}.`,
    picture: (
      <div className="how-live" inert>
        <PresetGallery presets={presets} />
      </div>
    ),
    ground: 'sheet',
  };
}

/**
 * The launch offer of a sign-in offered at first run, in its service's words and colours: its
 * mark, large, over the offer's label, on its own ground, with its mark repeated as a pattern
 * that fills the corner and fades out. It comes first, so a new user sees it on every step.
 */
function offerSlide(preset: ProviderPreset, offer: Offer): Slide {
  return {
    // The picture says the title; the words under it go on from there.
    title: offer.tagline || offer.title,
    text: offer.text,
    picture: <OfferPicture preset={preset} offer={offer} />,
    description: offer.headline?.join(' '),
    ground: 'promo',
  };
}

/** One cell of the pattern, in points: three marks, the second row half a mark across. */
const CELL = { width: 20, height: 32.21 };
const TILED = [
  [2.5, 3],
  [-7.5, 19.1],
  [12.5, 19.1],
];

/**
 * An offer's colours as the variables its picture and card are drawn with: its ground's first,
 * middle and last stops, and its mark's. The stylesheet blends them into the theme.
 */
export function offerColours(offer: Offer): CSSProperties | undefined {
  const ends = (stops: string[] | undefined) =>
    stops?.length ? [stops[0], stops[Math.floor(stops.length / 2)], stops.at(-1)!] : undefined;
  const ground = ends(offer.ground);
  const mark = ends(offer.mark);
  const light = ends(offer.groundLight);
  const lightMark = ends(offer.markLight);
  if (!ground) return undefined;
  return {
    ...(lightMark && {
      '--offer-n0': lightMark[0],
      '--offer-n1': lightMark[1],
      '--offer-n2': lightMark[2],
    }),
    ...(light && { '--offer-l0': light[0], '--offer-l1': light[1], '--offer-l2': light[2] }),
    '--offer-g0': ground[0],
    '--offer-g1': ground[1],
    '--offer-g2': ground[2],
    ...(mark && { '--offer-m0': mark[0], '--offer-m1': mark[1], '--offer-m2': mark[2] }),
  } as CSSProperties;
}

/**
 * Whether an offer's light-mode ground (its ground, unless it gives one) is a dark one, which keeps its light marks and type in
 * light mode too: the middle stop's relative luminance.
 */
export function darkInLight(offer: Offer): boolean {
  const stops = offer.groundLight?.length ? offer.groundLight : offer.ground;
  const hex = stops?.[Math.floor((stops?.length ?? 0) / 2)]?.match(/^#([0-9a-f]{6})$/i)?.[1];
  if (!hex) return false;
  const [r, g, b] = [0, 2, 4].map((at) => {
    const c = parseInt(hex.slice(at, at + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 0.2;
}

/**
 * The offer's mark repeated as a pattern over the whole of what holds it, which the stylesheet
 * fades out toward the top left; nothing without a mark.
 */
export function OfferTiles({ preset }: { preset: ProviderPreset }) {
  const id = useId();
  if (!preset.icon) return null;
  return (
    <svg className="how-promo-tiles" aria-hidden="true">
      <defs>
        <pattern
          id={`${id}-tile`}
          patternUnits="userSpaceOnUse"
          width={CELL.width}
          height={CELL.height}
        >
          {/* The mark's art spans 24 across and from 4 to 20 down; a cell's is 15 across. */}
          {TILED.map(([x, y]) => (
            <path
              key={`${x} ${y}`}
              d={preset.icon}
              transform={`translate(${x} ${y - 4 * 0.625}) scale(0.625)`}
            />
          ))}
        </pattern>
      </defs>
      <rect width="100%" height="100%" fill={`url(#${id}-tile)`} />
    </svg>
  );
}

/** Whose offer it is: its service's logo, else its mark and name. */
export function OfferBrand({
  preset,
  offer,
  square,
}: {
  preset: ProviderPreset;
  offer: Offer;
  square?: boolean;
}) {
  return offer.logo ? (
    <svg className="how-promo-logo" viewBox={offer.logo.viewBox} aria-label={preset.name}>
      <path d={offer.logo.path} />
    </svg>
  ) : (
    <span className="how-promo-brand">
      {preset.icon && (
        <svg viewBox={square ? '0 0 24 24' : '0 3.5 24 17'} aria-hidden="true">
          <path d={preset.icon} />
        </svg>
      )}
      {preset.name}
    </span>
  );
}

function OfferPicture({ preset, offer }: { preset: ProviderPreset; offer: Offer }) {
  // Several cards: one for each thing the offer gives, fanned as its service's own site draws
  // them, each in its own ground where it gives one.
  if (offer.cards && offer.cards.length > 1) {
    return (
      <div className="how-promo-fan" data-layout={offer.cards.length >= 4 ? 'grid' : undefined}>
        {offer.cards.map((card) => {
          // A card for a model with a brand of its own wears that brand's name and mark, not
          // the service's logo.
          const own = card.brand && card.icon;
          return (
            <OfferCard
              key={card.headline.join(' ')}
              preset={own ? { ...preset, name: card.brand!, icon: card.icon } : preset}
              offer={{
                ...offer,
                ground: card.ground?.length ? card.ground : offer.ground,
                logo: own ? undefined : offer.logo,
              }}
              lines={card.headline}
              square={!!own}
              even
            />
          );
        })}
      </div>
    );
  }
  return (
    <OfferCard
      preset={preset}
      offer={offer}
      lines={offer.headline?.length ? offer.headline : [offer.title]}
    />
  );
}

/**
 * A launch card: the service's mark and name at the top, the offer's label opposite, and its
 * display type at the bottom, over its ground with its mark's pattern filling the corner. Its
 * first line is large and the rest go under it, smaller; `even` sets every line large.
 */
function OfferCard({
  preset,
  offer,
  lines,
  even,
  square,
}: {
  preset: ProviderPreset;
  offer: Offer;
  lines: string[];
  even?: boolean;
  /** Its mark fills a square, as a model's own brand's does, not the service's wide one. */
  square?: boolean;
}) {
  const ground = offer.ground?.length ? offer.ground : undefined;
  const [first, ...rest] = lines;
  return (
    <div
      className="how-promo"
      style={offerColours(offer)}
      data-branded={!!ground || undefined}
      data-dark-light={darkInLight(offer) || undefined}
    >
      <OfferTiles preset={preset} />
      <div className="how-promo-top">
        <OfferBrand preset={preset} offer={offer} square={square} />
        <span className="setup-offer-badge">{offer.badge}</span>
      </div>
      <div className="how-promo-type">
        <span className="how-promo-headline">{first}</span>
        {rest.map((line) => (
          <span key={line} className={even ? 'how-promo-headline' : 'how-promo-subline'}>
            {line}
          </span>
        ))}
      </div>
    </div>
  );
}

/**
 * Beside the setup wizard: how River Pilot works, one thing at a time, a picture over its words, with
 * a dot for each and a way back and on. Its top corner hides it, from step to step and from then
 * on; hidden, the same corner of the wizard offers it again. The pictures are not read out: the words say it all.
 *
 * It moves on by itself: the current dot fills over the time a slide stays (`--how-stay` in
 * firstrun.css), and the slide changes as it is full. Pointing at it holds it; a slide the user
 * picks starts its time again. Asked for less motion, the dot never fills and nothing moves on.
 */
/** Where it is kept that the examples were hidden, so they stay hidden from step to step. */
const HIDDEN_KEY = 'river-pilot-setup-examples-hidden';

function examplesHidden() {
  try {
    return localStorage.getItem(HIDDEN_KEY) === '1';
  } catch {
    return false;
  }
}

export function HowItWorks() {
  const { addable: presets } = useAddable(useContext(SetupPresets));
  const [hidden, setHidden] = useState(examplesHidden);
  const offering = presets?.filter((preset) => preset.firstRun && preset.signIn && preset.offer);
  const { shown: shownOffer } = useLaunchOffers(offering);
  // The offer's slide comes only while its service says the offer is on (`launchOffer.ts`).
  const offered = offering?.find((preset) => shownOffer(preset));
  const offer = offered && shownOffer(offered);
  const slides = [
    ...(offered && offer ? [offerSlide(offered, offer)] : []),
    ...SLIDES,
    ...(presets?.length ? [providersSlide(presets)] : []),
  ];
  const count = slides.length;
  // The slide shown, by its title, so one that comes or goes before it (the offer, once its
  // service answers) does not move the user off it; none picked yet, the first. `turn` counts
  // every change, so a slide shown again, picked or not, starts its time again.
  const [shown, setShown] = useState<{ title?: string; turn: number }>({ turn: 0 });
  const { turn } = shown;
  const at = Math.max(
    0,
    slides.findIndex((slide) => slide.title === shown.title),
  );
  const go = (to: (index: number) => number) =>
    setShown((was) => ({ title: slides[to(at)].title, turn: was.turn + 1 }));
  const previous = () => {
    go((index) => (index + count - 1) % count);
  };
  const next = () => {
    go((index) => (index + 1) % count);
  };
  const show = (index: number) => {
    go(() => index);
  };
  const hide = () => {
    try {
      localStorage.setItem(HIDDEN_KEY, '1');
    } catch {
      // Nowhere to keep it: they are hidden for as long as this step is shown.
    }
    setHidden(true);
  };
  const unhide = () => {
    try {
      localStorage.removeItem(HIDDEN_KEY);
    } catch {
      // Nothing was kept, so there is nothing to forget.
    }
    setHidden(false);
  };
  // Hidden, the step has the window to itself, and a quiet way to have them back at its corner.
  if (hidden)
    return (
      <button type="button" className="how-unhide" onClick={unhide}>
        Show examples
      </button>
    );
  return (
    <div className="first-run-how">
      <button
        type="button"
        className="how-step how-hide"
        aria-label="Hide examples"
        title="Hide these examples"
        onClick={hide}
      >
        <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <path d="m4 4 8 8m0-8-8 8" />
        </svg>
      </button>
      <section className="how-carousel" aria-roledescription="carousel" aria-label="How it works">
        <div className="how-slides">
          {slides.map(({ title, text, picture, description, ground }, index) => (
            <figure
              key={title}
              className="how-slide"
              aria-roledescription="slide"
              aria-label={`${index + 1} of ${count}`}
              aria-description={description}
              aria-hidden={index !== at}
              inert={index !== at}
              data-on={index === at || undefined}
            >
              <div className="how-shows" data-ground={ground} aria-hidden="true">
                {picture}
              </div>
              <figcaption>
                <strong>{title}</strong>
                <span>{text}</span>
              </figcaption>
            </figure>
          ))}
        </div>
        <div className="how-nav">
          <div className="how-dots">
            {slides.map(({ title }, index) => (
              <button
                key={title}
                type="button"
                aria-label={title}
                aria-current={index === at || undefined}
                onClick={() => show(index)}
              >
                {index === at && (
                  <i key={turn} onAnimationEnd={() => go((was) => (was + 1) % count)} />
                )}
              </button>
            ))}
          </div>
          <button
            type="button"
            className="how-step"
            aria-label="Previous"
            title="Previous"
            onClick={previous}
          >
            <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
              <path d="m10 3.5-4.5 4.5 4.5 4.5" />
            </svg>
          </button>
          <button type="button" className="how-step" aria-label="Next" title="Next" onClick={next}>
            <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
              <path d="m6 3.5 4.5 4.5-4.5 4.5" />
            </svg>
          </button>
        </div>
      </section>
    </div>
  );
}
