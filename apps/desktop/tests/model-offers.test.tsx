// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { offerView } from '../src/modelOffer';
import { Palette } from '../src/Palette';
import { defaultConfig, type ModelOffer } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));

const DAY = 86_400_000;
const NOW = new Date(2026, 11, 28, 12).getTime();
/** Noon on January 28, here. */
const JAN_28 = new Date(2027, 0, 28, 12).getTime();
const day = (at: number, options: Intl.DateTimeFormatOptions = {}) =>
  new Date(at).toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...options });

const offer = (overrides: Partial<ModelOffer> = {}): ModelOffer => ({
  requiresTraceSharing: false,
  billingMode: 'included',
  isFree: false,
  isPromo: false,
  ...overrides,
});

it('words a promotion with the service’s badge, else its own, and the day it ends', () => {
  const promo = offer({ isPromo: true, offerLabel: 'Free for 1 month', promoEndsAtMs: JAN_28 });
  expect(offerView(promo, NOW)).toEqual({
    badge: 'Promo',
    note: `Ends ${day(JAN_28)}`,
    details: `Free for 1 month · Ends ${day(JAN_28)}`,
  });
  expect(offerView({ ...promo, badge: 'Launch week' }, NOW)?.badge).toBe('Launch week');
});

it('names the last day a promotion runs, and its year only when that is far off', () => {
  const ends = (promoEndsAtMs: number) =>
    offerView(offer({ isPromo: true, promoEndsAtMs }), NOW)?.note;
  // It ends as January 28 begins: the 27th is the last day to use it.
  expect(ends(new Date(2027, 0, 28).getTime())).toBe(
    `Ends ${day(new Date(2027, 0, 27).getTime())}`,
  );
  const far = NOW + 400 * DAY;
  expect(ends(far)).toBe(`Ends ${day(far, { year: 'numeric' })}`);
});

it('says nothing of an offer that ended, is missing, or bills in a way it does not know', () => {
  expect(offerView(undefined, NOW)).toBeUndefined();
  expect(offerView(offer({ badge: 'Promo', isPromo: true, promoEndsAtMs: NOW }), NOW)).toBe(
    undefined,
  );
  for (const billingMode of ['barter', 'toString', undefined])
    expect(
      offerView({ ...offer({ badge: 'Promo' }), billingMode } as unknown as ModelOffer, NOW),
    ).toBeUndefined();
});

it('says how use is paid for only when it can cost something', () => {
  const billed = (billingMode: ModelOffer['billingMode'], isFree = false) => {
    const view = offerView(offer({ billingMode, isFree }), NOW)!;
    return [view.badge, view.note, view.details];
  };
  expect(billed('included')).toEqual([undefined, '', '']);
  expect(billed('included_with_payg')).toEqual([
    undefined,
    '',
    'Included in your plan, then pay as you go',
  ]);
  expect(billed('payg')).toEqual([undefined, 'Pay as you go', 'Pay as you go']);
  expect(billed('payg', true)).toEqual(['Free', '', '']);
});

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const choose = vi.fn(async () => {});

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => stored.set(key, value),
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const soon = Date.now() + 30 * DAY;
const MODELS: [string, unknown][] = [
  ['promo', offer({ isPromo: true, offerLabel: 'Free for 1 month', promoEndsAtMs: soon })],
  ['badged', offer({ badge: 'Launch week', isPromo: true, billingMode: 'payg' })],
  ['ended', offer({ badge: 'Over', isPromo: true, promoEndsAtMs: Date.now() - DAY })],
  ['paid', offer({ billingMode: 'payg' })],
  ['overage', offer({ billingMode: 'included_with_payg' })],
  ['included', offer()],
  ['newer', { ...offer({ badge: 'Barter' }), billingMode: 'barter' }],
  ['plain', undefined],
];

async function open(anchor?: DOMRect, current = 'hosted/plain') {
  vi.mocked(backend).mockResolvedValue({
    models: MODELS.map(([model, listed]) => ({
      id: `hosted/${model}`,
      model,
      provider: 'hosted',
      providerName: 'Hosted',
      api: 'responses',
      offer: listed,
    })),
    errors: [],
  });
  await act(async () =>
    root.render(
      <Palette
        config={{ ...defaultConfig, defaultModel: current }}
        current={current}
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        used={MODELS.map(([model]) => `hosted/${model}`)}
        anchor={anchor}
        choose={choose}
        close={vi.fn()}
      />,
    ),
  );
  await vi.waitFor(() => expect(container.querySelector('[role="option"]')).not.toBeNull());
}

const row = (model: string) =>
  [...container.querySelectorAll<HTMLElement>('[role="option"]')].find(
    (option) => option.querySelector('strong')?.title === `hosted/${model}`,
  )!;
const shown = (model: string) => [
  row(model).querySelector('.model-free')?.textContent,
  row(model).querySelector('small')?.textContent,
  row(model).title,
];
const details = () => container.querySelector('.palette-offer')?.textContent;

it('marks each model’s offer on its row and says all of it beside the list', async () => {
  await open();
  const ends = `Ends ${day(soon)}`;
  expect(shown('promo')).toEqual(['Promo', ends, `Free for 1 month · ${ends}`]);
  expect(shown('badged')).toEqual(['Launch week', 'Pay as you go', 'Pay as you go']);
  expect(shown('paid')).toEqual([undefined, 'Pay as you go', 'Pay as you go']);
  expect(shown('overage')).toEqual([
    undefined,
    undefined,
    'Included in your plan, then pay as you go',
  ]);
  for (const model of ['ended', 'included', 'newer', 'plain'])
    expect(shown(model)).toEqual([undefined, undefined, '']);
  expect(container.textContent).not.toMatch(/\p{Sc}/u);

  expect(details()).toBeUndefined();
  await act(async () => row('promo').click());
  expect(details()).toBe(`Free for 1 month · ${ends}`);
  await act(async () => row('overage').click());
  expect(details()).toBe('Included in your plan, then pay as you go');
});

it('drops a promotion that ends while the menu is open', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] });
  try {
    await open();
    expect(shown('promo')[0]).toBe('Promo');
    vi.setSystemTime(soon);
    await act(async () => vi.advanceTimersByTime(30_000));
    expect(shown('promo')).toEqual([undefined, undefined, '']);
    expect(shown('paid')[1]).toBe('Pay as you go');
  } finally {
    vi.useRealTimers();
  }
});

it('keeps the offer beside a search result’s provider, and the keyboard on the rows', async () => {
  await open();
  const input = container.querySelector('input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'p');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(row('paid').querySelector('small')?.textContent).toBe('Hosted · Pay as you go');
  const active = () => container.querySelector('[aria-selected="true"] strong')?.textContent;
  const first = active();
  await act(async () =>
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true })),
  );
  expect(active()).not.toBe(first);
});

it('says how use is paid for once when the service’s own words already do', () => {
  const paid = offer({ billingMode: 'payg' });
  const words = offerView(paid, NOW)!.note;
  const view = offerView({ ...paid, badge: words, offerLabel: words }, NOW)!;
  expect(view).toEqual({ badge: words, note: '', details: words });
  // A badge that says something else leaves it beside the name, and the day it ends stays.
  expect(offerView({ ...paid, badge: 'New' }, NOW)!.note).toBe(words);
  expect(offerView({ ...paid, badge: words, promoEndsAtMs: JAN_28 }, NOW)!.note).toBe(
    `Ends ${day(JAN_28)}`,
  );
});

it('marks offers in the composer’s list, whose choice is still one click', async () => {
  await open(new DOMRect(), 'hosted/promo');
  expect(shown('promo').slice(0, 2)).toEqual(['Promo', `Ends ${day(soon)}`]);
  expect(shown('paid')[1]).toBe('Pay as you go');
  await act(async () => row('paid').click());
  expect(choose).toHaveBeenCalledWith('hosted/paid', expect.any(String), null, expect.anything());
});
