// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { DaemonCapabilities } from '../src/hooks';
import { darkInLight, HowItWorks, SetupPresets } from '../src/HowItWorks';
import type { ProviderPreset } from '../src/types';

it('shows four things one at a time, each over a picture that is not read out, and moves on by itself', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => root.render(<HowItWorks />));

  const slides = [...container.querySelectorAll('.how-slide')];
  expect(slides.map((slide) => slide.querySelector('strong')!.textContent)).toEqual([
    'Run many agents at once',
    'They keep working while you’re away',
    'Only what needs you reaches you',
    'Every change comes back as a pull request',
  ]);
  // Each has its own place in the worn theme's sheet of pictures, which the stylesheet shows.
  expect(
    slides.map((slide) => {
      const shows = slide.querySelector('.how-shows')!;
      expect(shows.getAttribute('aria-hidden')).toBe('true');
      return shows.querySelector<HTMLElement>('.how-taken')!.dataset.shot;
    }),
  ).toEqual(['0', '1', '2', '3']);

  const showing = () =>
    slides.flatMap((slide, index) => (slide.hasAttribute('data-on') ? [index] : []));
  const click = (label: string) =>
    act(async () => (container.querySelector(`[aria-label="${label}"]`) as HTMLElement).click());
  expect(showing()).toEqual([0]);
  expect(slides[1].getAttribute('aria-hidden')).toBe('true');
  await click('Next');
  expect(showing()).toEqual([1]);
  await click('Every change comes back as a pull request');
  expect(showing()).toEqual([3]);
  // On from the last comes back round to the first, and back from the first to the last.
  await click('Next');
  expect(showing()).toEqual([0]);
  await click('Previous');
  expect(showing()).toEqual([3]);
  // It moves on by itself once the current dot has filled, and only the current dot fills.
  const filling = () => [...container.querySelectorAll('.how-dots i')];
  expect(filling()).toHaveLength(1);
  expect(filling()[0].parentElement!.getAttribute('aria-current')).toBe('true');
  // React listens for the prefixed name where the browser has no AnimationEvent, as jsdom has not.
  const ended = 'AnimationEvent' in window ? 'animationend' : 'webkitAnimationEnd';
  await act(async () => filling()[0].dispatchEvent(new Event(ended, { bubbles: true })));
  expect(showing()).toEqual([0]);
  expect(container.querySelector('.how-count')).toBeNull();

  await act(async () => root.unmount());
  container.remove();
});

const preset = (id: string, name: string, more: Partial<ProviderPreset>): ProviderPreset => ({
  id,
  name,
  description: `What ${name} is.`,
  connect: 'key',
  default: true,
  order: 1,
  providers: [],
  ...more,
});

it('adds a slide for the account this build offers or any provider, showing the list itself', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const show = (presets: ProviderPreset[] | undefined) =>
    act(async () =>
      root.render(
        // A daemon that asks its service whether an offer is on.
        <DaemonCapabilities value={['provider_offer']}>
          <SetupPresets value={presets}>
            <HowItWorks />
          </SetupPresets>
        </DaemonCapabilities>,
      ),
    );
  const last = () => [...container.querySelectorAll('.how-slide')].at(-1)!;
  const said = () => [
    last().querySelector('strong')!.textContent,
    last().querySelector('figcaption span')!.textContent,
  ];

  // Until the host has said what it offers, the four slides stand alone.
  await show(undefined);
  expect(container.querySelectorAll('.how-slide')).toHaveLength(4);

  const keyed = ['Alpha', 'Beta', 'Gamma', 'Delta'].map((name) => preset(name, name, {}));
  const local = preset('local', 'Local', { connect: 'local' });
  await show([
    preset('hosted', 'Hosted', { connect: 'sign-in', signIn: 'hosted', firstRun: true }),
    ...keyed,
    local,
  ]);
  expect(container.querySelectorAll('.how-slide')).toHaveLength(5);
  expect(container.querySelectorAll('.how-dots button')).toHaveLength(5);
  // It names the account by the preset's own name, and the first few keys there are.
  expect(said()).toEqual([
    'Use Hosted or any provider',
    'Sign in to Hosted, or add your own key for Alpha, Beta, Gamma and more.',
  ]);
  // Its picture is the list "Add provider" shows, with nothing in it to choose or to focus.
  const live = last().querySelector('.how-shows .how-live')!;
  expect(live.hasAttribute('inert')).toBe(true);
  expect(
    [...live.querySelectorAll('.add-provider-section')].map((each) => each.textContent),
  ).toEqual(['Sign in with an account', 'Use an API key', 'Run your own']);
  expect(
    [...live.querySelectorAll('.add-provider-option-name')].map((each) => each.textContent),
  ).toEqual(['Hosted', 'Alpha', 'Beta', 'Gamma', 'Delta', 'Local']);
  expect(live.querySelector('button, input, [role="option"]')).toBeNull();

  // A launch offer gets a slide of its own, first, in the service's words.
  const offer = {
    badge: 'Launch offer',
    title: 'Free tokens',
    text: 'Sign in with a Hosted account and use its models at no cost.',
  };
  await show([
    preset('hosted', 'Hosted', {
      connect: 'sign-in',
      signIn: 'hosted',
      firstRun: true,
      offer,
    }),
    ...keyed,
  ]);
  const slides = [...container.querySelectorAll('.how-slide')];
  expect(slides).toHaveLength(6);
  expect(slides[0].querySelector('strong')!.textContent).toBe(offer.title);
  // Where the picture already says the title, the words under it say something else.
  await show([
    preset('hosted', 'Hosted', {
      connect: 'sign-in',
      signIn: 'hosted',
      firstRun: true,
      offer: { ...offer, tagline: 'Use open models' },
    }),
    ...keyed,
  ]);
  expect(container.querySelector('.how-slide strong')!.textContent).toBe('Use open models');
  await show([
    preset('hosted', 'Hosted', { connect: 'sign-in', signIn: 'hosted', firstRun: true, offer }),
    ...keyed,
  ]);
  expect(slides[0].querySelector('figcaption span')!.textContent).toBe(offer.text);
  expect(slides[0].querySelector('.setup-offer-badge')!.textContent).toBe(offer.badge);
  expect(slides[0].querySelector('.how-shows')!.getAttribute('data-ground')).toBe('promo');
  // With no colours of its own it keeps the theme's.
  expect(slides[0].querySelector('.how-promo')!.hasAttribute('data-branded')).toBe(false);
  expect(slides[0].hasAttribute('data-on')).toBe(true);
  expect(said()).toEqual([
    'Use Hosted or any provider',
    'Sign in to Hosted, or add your own key for Alpha, Beta, Gamma and more.',
  ]);
  // In the service's colours: its ground, its mark in a gradient and repeated as a pattern.
  await show([
    preset('hosted', 'Hosted', {
      connect: 'sign-in',
      signIn: 'hosted',
      firstRun: true,
      icon: 'M3 4h18v6H3Z',
      offer: {
        ...offer,
        ground: ['#000011', '#000022'],
        groundLight: ['#ddeeff', '#bbccff'],
        mark: ['#eeeeff', '#ccccdd'],
      },
    }),
    ...keyed,
  ]);
  const branded = container.querySelector<HTMLElement>('.how-slide .how-promo')!;
  expect(branded.hasAttribute('data-branded')).toBe(true);
  // Its colours go to the stylesheet, which blends them into the theme.
  expect(
    ['--offer-g0', '--offer-g1', '--offer-g2', '--offer-m0', '--offer-m1', '--offer-m2'].map(
      (name) => branded.style.getPropertyValue(name),
    ),
  ).toEqual(['#000011', '#000022', '#000022', '#eeeeff', '#ccccdd', '#ccccdd']);
  // And its own light ground, for light mode.
  expect(
    ['--offer-l0', '--offer-l1', '--offer-l2'].map((name) => branded.style.getPropertyValue(name)),
  ).toEqual(['#ddeeff', '#bbccff', '#bbccff']);
  // A pale light ground takes the theme's dark type; a dark one keeps light marks.
  expect(branded.hasAttribute('data-dark-light')).toBe(false);
  expect(darkInLight({ ...offer, groundLight: ['#0e1d4a', '#1c3f9a', '#2f63d8'] })).toBe(true);
  expect(darkInLight({ ...offer, groundLight: ['#dfeaff', '#c9dfff'] })).toBe(false);
  expect(darkInLight(offer)).toBe(false);
  // Its display type is the title, unless it gives lines of its own; no large mark.
  expect(branded.querySelector('.how-promo-headline')!.textContent).toBe('Free tokens');
  expect(branded.querySelector('.how-promo-brand')!.textContent).toBe('Hosted');
  expect(branded.querySelectorAll('pattern path')).toHaveLength(3);

  // An offer of several cards fans them, each with its own lines, all large, on its own
  // ground where it gives one, else the offer's.
  await show([
    preset('hosted', 'Hosted', {
      connect: 'sign-in',
      signIn: 'hosted',
      firstRun: true,
      icon: 'M3 4h18v6H3Z',
      offer: {
        ...offer,
        ground: ['#000011', '#000022'],
        cards: [
          { headline: ['Free one'] },
          { headline: ['Free two', 'second line'], ground: ['#111133', '#222244'] },
        ],
      },
    }),
    ...keyed,
  ]);
  const fanned = [...container.querySelectorAll<HTMLElement>('.how-promo-fan > .how-promo')];
  expect(
    fanned.map((card) =>
      [...card.querySelectorAll('.how-promo-headline')].map((line) => line.textContent),
    ),
  ).toEqual([['Free one'], ['Free two', 'second line']]);
  expect(fanned.map((card) => card.style.getPropertyValue('--offer-g0'))).toEqual([
    '#000011',
    '#111133',
  ]);
  expect(fanned.map((card) => card.querySelector('.setup-offer-badge')!.textContent)).toEqual([
    'Launch offer',
    'Launch offer',
  ]);

  // A build that offers no account at first run says so by leaving it out.
  await show([...keyed, local]);
  expect(said()).toEqual([
    'Use any provider',
    'Add your own key for Alpha, Beta, Gamma and more, or run a local model.',
  ]);

  await act(async () => root.unmount());
  container.remove();
});

it('can be hidden, stays hidden from then on, and can be had back', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  localStorage.clear();
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => root.render(<HowItWorks />));
  expect(container.querySelector('.how-carousel')).not.toBeNull();

  await act(async () =>
    (container.querySelector('[aria-label="Hide examples"]') as HTMLElement).click(),
  );
  expect(container.querySelector('.first-run-how')).toBeNull();

  // The next step of setup draws it anew, and it is still hidden.
  await act(async () => root.unmount());
  const again = createRoot(container);
  await act(async () => again.render(<HowItWorks />));
  expect(container.querySelector('.first-run-how')).toBeNull();

  // Hidden, it offers itself again, and asked for it is back and stays back.
  const offer = [...container.querySelectorAll('button')].find(
    (button) => button.textContent === 'Show examples',
  )!;
  await act(async () => offer.click());
  expect(container.querySelector('.how-carousel')).not.toBeNull();
  await act(async () => again.unmount());
  const third = createRoot(container);
  await act(async () => third.render(<HowItWorks />));
  expect(container.querySelector('.how-carousel')).not.toBeNull();
  await act(async () => third.unmount());
  localStorage.clear();
  container.remove();
});

it('marks the promo card fan as a grid only when four or more cards render', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const makeCards = (count: number) =>
    Array.from({ length: count }, (_, index) => ({ headline: [`Free card ${index + 1}`] }));
  const renderCount = (count: number) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={['provider_offer']}>
          <SetupPresets
            value={[
              preset('hosted', 'Hosted', {
                connect: 'sign-in',
                signIn: 'hosted',
                firstRun: true,
                offer: {
                  badge: 'Launch offer',
                  title: 'Free tokens',
                  text: 'Sign in for free tokens.',
                  cards: makeCards(count),
                },
              }),
            ]}
          >
            <HowItWorks />
          </SetupPresets>
        </DaemonCapabilities>,
      ),
    );

  for (const [count, expected] of [
    [2, null],
    [3, null],
    [4, 'grid'],
    [5, 'grid'],
    [3, null],
  ] as const) {
    await renderCount(count);
    const fan = container.querySelector<HTMLElement>('.how-promo-fan');
    expect(fan).not.toBeNull();
    expect(fan!.querySelectorAll(':scope > .how-promo')).toHaveLength(count);
    expect(fan!.getAttribute('data-layout')).toBe(expected);
  }

  await act(async () => root.unmount());
  container.remove();
});
