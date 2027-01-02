// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { HowItWorks, SetupPresets } from '../src/HowItWorks';
import { resetLaunchOffersForTest, useLaunchOffers } from '../src/launchOffer';
import type { ProviderPreset } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));

const offer = {
  badge: 'Launch offer',
  title: 'Free tokens',
  text: 'Sign in with a Hosted account and use its models at no cost.',
  url: 'https://auth.example/offer',
};

const hosted: ProviderPreset = {
  id: 'hosted',
  name: 'Hosted',
  description: 'What Hosted is.',
  connect: 'sign-in',
  signIn: 'hosted',
  firstRun: true,
  default: true,
  order: 1,
  providers: [],
  offer,
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetLaunchOffersForTest();
  vi.mocked(backend).mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

/** What the window's daemon says it answers; an older one names no `provider_offer`. */
let capabilities = ['provider_offer'];

const show = (presets: ProviderPreset[]) =>
  act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <SetupPresets value={presets}>
          <HowItWorks />
        </SetupPresets>
      </DaemonCapabilities>,
    ),
  );
const titles = () =>
  [...container.querySelectorAll('.how-slide strong')].map((title) => title.textContent);
const showing = () => container.querySelector('.how-slide[data-on] strong')?.textContent;
const answers = () =>
  vi.mocked(backend).mock.calls.filter(([method]) => method === 'provider_offer');

it('shows the offer’s slide only once its service says the offer is on', async () => {
  let answer!: (said: unknown) => void;
  vi.mocked(backend).mockImplementation(
    () => new Promise((resolve) => (answer = resolve)) as ReturnType<typeof backend>,
  );
  await show([hosted]);
  // Not while it is asked.
  expect(titles()).not.toContain('Free tokens');
  expect(answers()).toEqual([['provider_offer', { preset: 'hosted' }]]);
  await act(async () => answer({ shown: true }));
  expect(titles()[0]).toBe('Free tokens');
  expect(showing()).toBe('Free tokens');
  // Asked once a window, however often setup shows it again.
  await show([hosted]);
  expect(answers()).toHaveLength(1);
});

it('shows no offer’s slide while the service says it is off, or cannot say', async () => {
  vi.mocked(backend).mockResolvedValue({ shown: false });
  await show([hosted]);
  expect(titles()).not.toContain('Free tokens');
  expect(titles()).toHaveLength(5);

  resetLaunchOffersForTest();
  act(() => root.unmount());
  root = createRoot(container);
  vi.mocked(backend).mockRejectedValue(new Error('Unknown backend operation: provider_offer'));
  await show([hosted]);
  expect(titles()).not.toContain('Free tokens');
});

it('an offer the preset vouches for itself shows without asking', async () => {
  await show([{ ...hosted, offer: { ...offer, url: undefined } }]);
  expect(titles()[0]).toBe('Free tokens');
  expect(answers()).toHaveLength(0);
});

it('keeps the slide the user is on when the offer’s slide comes before it', async () => {
  let answer!: (said: unknown) => void;
  vi.mocked(backend).mockImplementation(
    () => new Promise((resolve) => (answer = resolve)) as ReturnType<typeof backend>,
  );
  await show([hosted]);
  await act(async () => (container.querySelector('[aria-label="Next"]') as HTMLElement).click());
  expect(showing()).toBe('They keep working while you’re away');
  await act(async () => answer({ shown: true }));
  expect(titles()[0]).toBe('Free tokens');
  expect(showing()).toBe('They keep working while you’re away');
});

it('shows no offer from a daemon too old to ask its service, whose presets name none to ask', async () => {
  capabilities = [];
  try {
    // An older daemon's preset: its offer as it was before `url` and `off`.
    const { url: _url, ...legacy } = offer;
    void _url;
    await show([{ ...hosted, offer: legacy }]);
    expect(titles()).not.toContain('Free tokens');
    expect(backend).not.toHaveBeenCalled();
  } finally {
    capabilities = ['provider_offer'];
  }
});

it('fans a card for each model only while the service offers them all', async () => {
  const carded: ProviderPreset = {
    ...hosted,
    offer: {
      ...offer,
      modelNames: [
        { id: 'lab/one', name: 'One' },
        { id: 'lab/two', name: 'Two' },
      ],
      cards: [
        { model: 'lab/one', headline: ['Free One'] },
        { model: 'lab/two', headline: ['Free Two'] },
      ],
    },
  };
  const fanned = () => container.querySelectorAll('.how-promo-fan > .how-promo').length;
  const again = async (said: unknown) => {
    resetLaunchOffersForTest();
    act(() => root.unmount());
    root = createRoot(container);
    vi.mocked(backend).mockResolvedValue(said);
    await show([carded]);
  };

  await again({ shown: true, models: ['lab/one', 'lab/two'] });
  expect(fanned()).toBe(2);
  // One model offered: the one card, which names only it.
  await again({ shown: true, models: ['lab/one'] });
  expect(fanned()).toBe(0);
  expect(container.querySelector('.how-promo')!.textContent).toContain('Free One');
  expect(container.querySelector('.how-promo')!.textContent).not.toContain('Two');
  // No list from the service: no card promises a model.
  await again({ shown: true });
  expect(fanned()).toBe(0);
});

it('runs a promotion only while the service offers every model it names', async () => {
  const promoted: ProviderPreset = {
    ...hosted,
    icon: 'M3 4h18v6H3Z',
    offer: {
      ...offer,
      tagline: 'Open models on Hosted',
      modelNames: [
        { id: 'lab/one', name: 'One' },
        { id: 'big/a', name: 'Alpha' },
        { id: 'big/b', name: 'Beta' },
        { id: 'big/c', name: 'Gamma' },
      ],
      cards: [{ model: 'lab/one', headline: ['Free One'] }, { headline: ['Free hosting'] }],
      liveCards: [
        { model: 'big/a', brand: 'A', icon: 'M2 2h20v20H2Z', headline: ['Free Alpha'] },
        { model: 'big/b', brand: 'B', icon: 'M4 4h16v16H4Z', headline: ['Free Beta'] },
        { model: 'big/c', headline: ['Free Gamma'] },
      ],
      live: [{ models: ['big/a', 'big/b', 'big/c'], tagline: 'Free big models on Hosted' }],
    },
  };
  const cards = () => [...container.querySelectorAll<HTMLElement>('.how-promo-fan > .how-promo')];
  const lines = () => cards().map((card) => card.querySelector('.how-promo-type')!.textContent);
  const again = async (models: string[]) => {
    resetLaunchOffersForTest();
    act(() => root.unmount());
    root = createRoot(container);
    vi.mocked(backend).mockResolvedValue({ shown: true, models });
    await show([promoted]);
  };

  // Every model of the promotion offered: its models' cards, and no other model's, under
  // its own heading; a card for no model always shows. A card with a brand wears that
  // brand's name and mark, on a square; one without, the service's.
  await again(['lab/one', 'big/a', 'big/b', 'big/c']);
  expect(lines()).toEqual(['Free hosting', 'Free Alpha', 'Free Beta', 'Free Gamma']);
  expect(showing()).toBe('Free big models on Hosted');
  expect(cards().map((card) => card.querySelector('.how-promo-brand')!.textContent)).toEqual([
    'Hosted',
    'A',
    'B',
    'Hosted',
  ]);
  expect(
    cards().map((card) => card.querySelector('.how-promo-brand svg')!.getAttribute('viewBox')),
  ).toEqual(['0 3.5 24 17', '0 0 24 24', '0 0 24 24', '0 3.5 24 17']);
  expect(cards()[1].querySelector('.how-promo-brand path')!.getAttribute('d')).toBe(
    'M2 2h20v20H2Z',
  );

  await again(['big/c', 'lab/one', 'big/a', 'big/b']);
  expect(lines()).toEqual(['Free hosting', 'Free Gamma', 'Free Alpha', 'Free Beta']);
  function Promotion() {
    const offers = useLaunchOffers([promoted]);
    const card = offers.card(promoted);
    return (
      <div title={offers.shown(promoted)?.title}>
        <strong>{card?.title}</strong>
        {card?.models?.map((model) => (
          <span key={model.name}>{model.name}</span>
        ))}
      </div>
    );
  }
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <Promotion />
      </DaemonCapabilities>,
    ),
  );
  expect(container.querySelector('div')!.title).toBe('Free Gamma');
  expect(container.querySelector('strong')!.textContent).toBe('Free Gamma + Alpha + Beta');
  expect([...container.querySelectorAll('span')].map((line) => line.textContent)).toEqual([
    'Gamma',
    'Alpha',
    'Beta',
  ]);

  // One of its models missing: no promotion. The offer is as it was without one, with the
  // cards of whatever the service does offer and its own heading.
  await again(['lab/one', 'big/a', 'big/b']);
  expect(lines()).toEqual(['Free One', 'Free hosting', 'Free Alpha', 'Free Beta']);
  expect(showing()).toBe('Open models on Hosted');
});
