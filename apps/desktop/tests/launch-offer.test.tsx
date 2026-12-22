// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { HowItWorks, SetupPresets } from '../src/HowItWorks';
import { resetLaunchOffersForTest } from '../src/launchOffer';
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
