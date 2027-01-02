// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { listen } from '@tauri-apps/api/event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { NoticeCards } from '../src/NoticeCards';
import { OfferChip, Palette } from '../src/Palette';
import { report } from '../src/report';
import { refreshSharing } from '../src/sharingOffers';
import { defaultConfig, type Config, type ModelOffer, type SharingOffer } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => {}) }));

/** A provider that signs in with an account, beside the default ones that use keys. */
const config: Config = {
  ...defaultConfig,
  providers: [
    ...defaultConfig.providers,
    {
      id: 'hosted',
      name: 'Hosted',
      preset: 'hosted',
      api: 'responses',
      baseUrl: 'https://hosted.example/v1',
      credential: 'session:hosted-account',
    },
  ],
};

const MODELS = {
  models: [
    { id: 'gpt-5.5', provider: 'openai', api: 'responses' },
    { id: 'hosted/kimi', provider: 'hosted', api: 'responses' },
    { id: 'hosted/other', provider: 'hosted', api: 'responses' },
  ],
  errors: [],
};

const PRESETS = [
  {
    id: 'hosted',
    name: 'Hosted',
    description: '',
    connect: 'sign-in',
    signIn: 'hosted-account',
    default: false,
    order: 1,
    providers: [],
    offer: { badge: 'Launch offer', title: 'Free Kimi', text: 'Sign up and use Kimi free.' },
  },
];

/**
 * Each test's states are newer than the last test's: the window keeps the
 * newest state of an account it has read, whichever test read it.
 */
let base = 0;

/** The account's offer, as its service words it. */
const offer = (overrides: Partial<SharingOffer> = {}): SharingOffer => ({
  account: 'hosted-account',
  name: 'Hosted',
  signIn: 1,
  offered: true,
  enabled: false,
  version: 3,
  revision: base,
  title: 'Share my conversations with Hosted',
  disclosure: 'Free models are available while you share.\n\nWhat is shared: your requests.',
  policyUrl: 'https://hosted.example/privacy',
  asked: false,
  promotion: {
    title: 'Free Kimi',
    label: 'Launch offer',
    text: 'Use Kimi for free while you share. Limits apply.',
    models: ['kimi'],
  },
  ...overrides,
  ...(overrides.revision !== undefined && { revision: base + overrides.revision }),
});

/** Answers the host: `offers` to `provider_sharing`, `answer` to `provider_sharing_set`. */
function host(
  offers: SharingOffer[],
  answer: unknown = { offer: null, changed: false },
  own?: ModelOffer | null,
) {
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'models')
      return {
        ...MODELS,
        models: MODELS.models.map((model) =>
          own !== undefined && model.id === 'hosted/kimi' ? { ...model, offer: own } : model,
        ),
      };
    if (method === 'provider_presets') return PRESETS;
    if (method === 'provider_sharing')
      return { accounts: offers.map((shown) => shown.account), offers };
    if (method === 'provider_sharing_set') {
      if (answer instanceof Error) throw answer;
      return answer;
    }
    return undefined;
  });
}

const calls = (method: string) =>
  vi
    .mocked(backend)
    .mock.calls.filter(([called]) => called === method)
    .map(([, params]) => params);

const choose = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function openMenu(anchor?: DOMRect, shown = config) {
  await act(async () => {
    root.render(
      <Palette
        anchor={anchor}
        config={shown}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={vi.fn()}
      />,
    );
  });
  await settle();
}

async function pick(model: string) {
  const find = () =>
    [...container.querySelectorAll<HTMLElement>('[role="option"]')].find((option) =>
      option.textContent?.includes(model),
    );
  // The list loads as the menu opens.
  for (let tries = 0; !find() && tries < 50; tries++) await settle();
  const row = find()!;
  await act(async () => row.click());
  await settle();
}

const ask = () => container.querySelector<HTMLElement>('.model-sharing');
const box = () => ask()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
const apply = () =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent === 'Apply',
  )!;

beforeEach(() => {
  base += 100;
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: vi.fn((key: string) => stored.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => stored.set(key, value)),
  });
  choose.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('opens consent instead of switching directly to a model that requires sharing', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await openMenu(new DOMRect());
  await pick('kimi');
  expect(choose).not.toHaveBeenCalled();
  expect(box().checked).toBe(false);
  expect(apply().disabled).toBe(true);
});

it('asks nothing for models whose provider signs in with no account', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await openMenu();
  expect(ask()).toBeNull();
  expect(apply().disabled).toBe(false);
});

it('asks for the data sharing a model needs, unchecked, and turns it on only when checked', async () => {
  host([offer()], {
    offer: offer({ enabled: true, asked: true, revision: 1 }),
    changed: false,
  });
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  // The provider's offer as its preset promotes it, the disclosure's first
  // paragraph, and its title on a box that starts unchecked.
  expect(ask()!.querySelector('.setup-offer-title')?.textContent).toBe('Free Kimi');
  expect(ask()!.querySelector('.setup-offer-badge')?.textContent).toBe('Launch offer');
  expect(ask()!.querySelector('.setup-offer-text')?.textContent).toBe(
    'Use Kimi for free while you share. Limits apply. How sharing works',
  );
  expect(ask()!.querySelector('label')?.textContent).toBe('Share my conversations with Hosted');
  // How sharing works opens the rest under the line.
  expect(ask()!.querySelector('.model-sharing-more')).toBeNull();
  await act(async () => ask()!.querySelector<HTMLButtonElement>('.model-sharing-how')!.click());
  expect(ask()!.querySelector('.model-sharing-more')?.textContent).toContain('What is shared');
  // Open, a Close sits by its title, and Done ends the words; either closes it.
  expect(ask()!.querySelector('.model-sharing-close')?.textContent).toBe('Close');
  await act(async () => ask()!.querySelector<HTMLButtonElement>('.model-sharing-close')!.click());
  expect(ask()!.querySelector('.model-sharing-more')).toBeNull();
  await act(async () => ask()!.querySelector<HTMLButtonElement>('.model-sharing-how')!.click());
  await act(async () => ask()!.querySelector<HTMLButtonElement>('.model-sharing-done')!.click());
  expect(ask()!.querySelector('.model-sharing-more')).toBeNull();
  expect(ask()!.querySelector('.model-sharing-how')?.textContent).toBe('How sharing works');
  expect(box().checked).toBe(false);
  // The model's own settings stay over the ask.
  expect(container.querySelector('.palette-footer')?.textContent).toContain('Reasoning effort');
  // Unchecked, Apply is shut: the model is offered only with the sharing on.
  expect(apply().disabled).toBe(true);
  expect(container.querySelector('.palette-hint')?.textContent).toBe(
    'Turn on data sharing to use this model for free',
  );

  await act(async () => box().click());
  expect(apply().disabled).toBe(false);
  await act(async () => apply().click());
  await settle();
  // Sharing is turned on for the words shown, then the model is chosen.
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'hosted-account', signIn: 1, enabled: true, version: 3 },
  ]);
  expect(choose).toHaveBeenCalledTimes(1);
  expect(choose.mock.calls[0][0]).toBe('hosted/kimi');
});

it('asks only for the models the sharing is for, when the service names them', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('hosted/other');
  expect(ask()).toBeNull();
  expect(apply().disabled).toBe(false);
  await pick('hosted/kimi');
  expect(ask()).not.toBeNull();
});

it('chooses nothing while the box is left unchecked, by click or by Enter', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('hosted/kimi');
  expect(box().checked).toBe(false);
  await act(async () => apply().click());
  await act(async () => {
    container
      .querySelector('input')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  await settle();
  expect(calls('provider_sharing_set')).toEqual([]);
  expect(choose).not.toHaveBeenCalled();
});

it('marks the models a sign-in’s offer is for as free, shared or not', async () => {
  host([offer({ enabled: true, asked: true })]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('hosted/kimi');
  const free = (id: string) =>
    [...container.querySelectorAll<HTMLElement>('[role="option"]')]
      .find((option) => option.textContent?.includes(id))
      ?.querySelector('.model-free')?.textContent;
  expect(free('hosted/kimi')).toBe('Free');
  // It leads the menu, under its own heading, once.
  const items = [...container.querySelectorAll<HTMLElement>('#model-options > li')];
  expect(items[0].textContent).toBe('Launch offer');
  expect(items[1].textContent).toContain('hosted/kimi');
  expect(
    [...container.querySelectorAll('[role="option"]')].filter((option) =>
      option.textContent?.includes('hosted/kimi'),
    ),
  ).toHaveLength(1);
  expect(free('hosted/other')).toBeUndefined();
  expect(free('gpt-5.5')).toBeUndefined();
});

/** A model's own offer, as its service lists it. */
const terms = (own: Partial<ModelOffer>): ModelOffer => ({
  requiresTraceSharing: true,
  billingMode: 'included_with_payg',
  isFree: false,
  isPromo: false,
  ...own,
});

it('goes by a model’s own offer, where it has one, over the sharing offer’s “Free”', async () => {
  const badges = async (own: ModelOffer | null) => {
    host([offer({ enabled: true, asked: true })], undefined, own);
    await act(async () => refreshSharing());
    // Each case lists its own models: a list is kept by the providers it is for.
    const [hosted] = config.providers.slice(-1);
    await openMenu(undefined, {
      ...config,
      providers: [...config.providers.slice(0, -1), { ...hosted, name: JSON.stringify(own) }],
    });
    await settle();
    return [...container.querySelectorAll('.model-free')].map((badge) => badge.textContent);
  };
  expect(await badges(terms({ badge: 'Free' }))).toEqual(['Free']);
  expect(await badges(terms({ isPromo: true }))).toEqual(['Promo']);
  expect(await badges(terms({}))).toEqual([]);
  const ended = terms({ isPromo: true, promoEndsAtMs: Date.now() - 60_000 });
  expect(await badges(ended)).toEqual([]);
  // One the host could not read, as with a newer way of billing.
  expect(await badges(null)).toEqual([]);
});

it.each([
  [terms({ isFree: true, billingMode: 'included' }), true],
  [terms({}), true],
  [terms({ badge: 'Launch week', isFree: true, billingMode: 'payg' }), true],
  [terms({ billingMode: 'payg' }), false],
  [terms({ isFree: true, promoEndsAtMs: 1 }), false],
  [null, false],
] as const)('checks the quick Free section against model terms %j', async (own, free) => {
  host([offer()], undefined, own);
  await act(async () => refreshSharing());
  await openMenu(new DOMRect(), {
    ...config,
    providers: config.providers.map((p) =>
      p.id === 'hosted' ? { ...p, name: `Quick ${JSON.stringify(own)}` } : p,
    ),
  });
  expect(container.querySelector('#model-options .palette-group')?.textContent).toBe(
    free ? 'Free' : undefined,
  );
});

it('says nothing of a model’s terms once they may have changed, until it lists them again', async () => {
  host([offer({ enabled: true, asked: true })], undefined, terms({ badge: 'Free' }));
  await act(async () => refreshSharing());
  const [hosted] = config.providers.slice(-1);
  await openMenu(undefined, { ...config, providers: [{ ...hosted, name: 'Terms' }] });
  const kimi = () =>
    [...container.querySelectorAll<HTMLElement>('[role="option"]')].find((option) =>
      option.textContent?.includes('hosted/kimi'),
    )!;
  const badge = () => kimi().querySelector('.model-free')?.textContent;
  expect(badge()).toBe('Free');
  // The host says so whoever changed it: another window, a command, a linked host's own.
  const change = () =>
    act(async () => {
      for (const [event, heard] of vi.mocked(listen).mock.calls)
        if (event === 'river-pilot-sign-in')
          heard({ event, id: 0, payload: { account: 'hosted-account', signIn: 1, ready: true } });
    });
  let answer!: { resolve(list: unknown): void; reject(error: Error): void };
  const answered = vi.mocked(backend).getMockImplementation()!;
  vi.mocked(backend).mockImplementation((method, params) =>
    method === 'models'
      ? new Promise((resolve, reject) => (answer = { resolve, reject }))
      : answered(method, params),
  );
  await change();
  expect(badge()).toBeUndefined();
  expect(kimi().title).toBe('');
  await act(async () => answer.reject(new Error('offline')));
  await settle();
  expect(badge()).toBeUndefined();
  await change();
  await act(async () =>
    answer.resolve({
      ...MODELS,
      models: MODELS.models.map((model) => ({ ...model, offer: terms({ billingMode: 'payg' }) })),
    }),
  );
  await settle();
  expect(badge()).toBeUndefined();
  expect(kimi().textContent).toContain('Pay as you go');
});

it('lists the free models in the order the offer names them, not alphabetically', async () => {
  host([offer({ promotion: { ...offer().promotion!, models: ['other', 'kimi'] } })]);
  await act(async () => refreshSharing());
  await openMenu();
  const free = [...container.querySelectorAll('[role="option"].promoted strong')];
  expect(free.map((item) => item.textContent)).toEqual(['hosted/other', 'hosted/kimi']);
  const nonPromoted = [...container.querySelectorAll('[role="option"]:not(.promoted)')];
  expect(nonPromoted.every((row) => !row.querySelector('.model-free'))).toBe(true);
});

it('keeps an unused older offer in Free and limits Recent to four models', async () => {
  host([offer({ promotion: { ...offer().promotion!, models: ['sample-1'] } })]);
  const answered = vi.mocked(backend).getMockImplementation()!;
  const models = ['sample-1', 'sample-2', 'a', 'b', 'c', 'd'].map((name) => ({
    id: `hosted/${name}`,
    provider: 'hosted',
    api: 'responses',
  }));
  vi.mocked(backend).mockImplementation(async (method, params) =>
    method === 'models'
      ? { ...MODELS, models: [...MODELS.models, ...models] }
      : answered(method, params),
  );
  await act(async () => refreshSharing());
  // Give the expanded catalog its own cache key.
  await openMenu(new DOMRect(), {
    ...config,
    providers: config.providers.map((p) => (p.id === 'hosted' ? { ...p, name: 'Sample' } : p)),
  });
  const rows = container.querySelectorAll('#model-options [role="option"]');
  expect(rows[0].querySelector('strong')?.textContent).toContain('sample-1');
  expect(rows[0].querySelector('.model-free')).not.toBeNull();
  expect(rows).toHaveLength(5);
});

it.each(['included', 'included_with_payg'] as const)(
  'lists %s models badged Free under Free though their use counts toward a limit',
  async (billingMode) => {
    const kimi = 'moonshotai/Kimi-K3.1-Pro';
    const deepseek = 'deepseek-ai/DeepSeek-V4.1-Flash-1214';
    const free = terms({ badge: 'Free', billingMode });
    const used = ['gpt-5.5', ...['a', 'b', 'c', 'd', 'e'].map((name) => `hosted/${name}`)];
    const models = [
      ...used.map((id) => ({ id, provider: id === 'gpt-5.5' ? 'openai' : 'hosted' })),
      // A later version, which makes the free one an older model.
      { id: 'hosted/later', model: deepseek.replace('4.1', '4.2'), provider: 'hosted' },
      ...[deepseek, kimi].map((model) => ({
        id: `hosted/${model}`,
        model,
        provider: 'hosted',
        offer: free,
      })),
    ].map((model) => ({ ...model, api: 'responses' }));
    const sections = async (promoted: string[], history: string[]) => {
      host([offer({ promotion: { ...offer().promotion!, models: promoted } })]);
      const answered = vi.mocked(backend).getMockImplementation()!;
      vi.mocked(backend).mockImplementation(async (method, params) =>
        method === 'models' ? { models, errors: [] } : answered(method, params),
      );
      await act(async () => refreshSharing());
      await act(async () =>
        root.render(
          <Palette
            key={`${promoted.length} ${history.length}`}
            anchor={new DOMRect()}
            // Give this catalog its own cache key.
            config={{
              ...config,
              providers: config.providers.map((p) =>
                p.id === 'hosted' ? { ...p, name: billingMode } : p,
              ),
            }}
            current="gpt-5.5"
            currentEffort="high"
            currentWindow={null}
            recent={[]}
            used={history}
            choose={choose}
            close={vi.fn()}
          />,
        ),
      );
      await settle();
      const found: Record<string, string[]> = {};
      let heading = '';
      for (const item of container.querySelectorAll('#model-options > li'))
        if (item.classList.contains('palette-group')) found[(heading = item.textContent!)] = [];
        else (found[heading] ??= []).push(item.querySelector('strong')!.title);
      return found;
    };
    const both = [`hosted/${kimi}`, `hosted/${deepseek}`];
    const one = await sections([kimi, deepseek], ['gpt-5.5']);
    expect(Object.keys(one)).toEqual(['Free', 'Recent']);
    expect(one.Free).toEqual(both);
    expect(await sections([kimi, deepseek], used)).toEqual({
      Free: both,
      Recent: used.slice(0, 4),
    });
    // The service's badge is enough for a model that the offer does not list.
    expect((await sections([kimi], used)).Free).toEqual(both);

    await pick('Kimi 3.1 Pro');
    expect(choose).not.toHaveBeenCalled();
    expect(box().checked).toBe(false);
  },
);

it("keeps an offer's models in a section of their own in the composer's list", async () => {
  const sections = () =>
    [...container.querySelectorAll('#model-options > li')].map((item) =>
      item.classList.contains('palette-group')
        ? `[${item.textContent}]`
        : item.querySelector('strong')!.textContent,
    );
  host([offer({ promotion: { ...offer().promotion!, models: ['other', 'kimi'] } })]);
  await act(async () => refreshSharing());
  // The thread's own model is the only one used, yet the offer's models lead, in its order.
  await openMenu(new DOMRect());
  expect(sections()).toEqual(['[Free]', 'hosted/other', 'hosted/kimi', '[Recent]', 'GPT-5.5']);
  // No offer: one list, with no headings.
  host([offer({ promotion: undefined })]);
  await act(async () => refreshSharing());
  await openMenu(new DOMRect());
  expect(sections().filter((line) => line?.startsWith('['))).toEqual([]);
});

const chip = () => container.querySelector<HTMLButtonElement>('.composer-offer .model-offer-pill');

/** The composer's chip, with the model menu open on its model when `menu`. */
async function composer(open: () => void, menu: boolean, current = 'gpt-5.5') {
  await act(async () =>
    root.render(
      <>
        <div className="composer-controls">
          <OfferChip config={config} current={current} linked={false} open={open} />
        </div>
        {menu && (
          <Palette
            config={config}
            current={current}
            select="hosted/kimi"
            currentEffort="high"
            currentWindow={null}
            recent={[]}
            choose={choose}
            close={vi.fn()}
          />
        )}
      </>,
    ),
  );
  await settle();
}

it('dismisses the composer promotion on click before the model menu renders', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  const open = vi.fn();
  await composer(open, false);
  for (let tries = 0; !chip() && tries < 50; tries++) await settle();
  expect(chip()!.textContent).toBe('Free KimiTry it');
  await act(async () => chip()!.click());
  expect(open).toHaveBeenCalledWith();
  expect(chip()).toBeNull();
  await composer(open, true);
  for (let tries = 0; !ask() && tries < 50; tries++) await settle();
  expect(ask()).not.toBeNull();
  expect(chip()).toBeNull();
  await composer(open, false);
  expect(chip()).toBeNull();
  // A new offer, by its title, shows again.
  host([offer({ promotion: { ...offer().promotion!, title: 'Free Kimi 2' }, revision: 1 })]);
  await act(async () => refreshSharing());
  await settle();
  expect(chip()!.textContent).toBe('Free Kimi 2Try it');
});

it("shows no chip once the thread uses the offer's model", async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await composer(vi.fn(), false, 'hosted/kimi');
  await settle();
  expect(chip()).toBeNull();
});

it('shows no offer, tag or ask while the service promotes nothing', async () => {
  host([offer({ promotion: undefined })]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  expect(ask()).toBeNull();
  expect(container.querySelector('.model-offer-pill')).toBeNull();
  expect(container.querySelector('.model-free')).toBeNull();
  expect(apply().disabled).toBe(false);
});

it('shows no chip, tag or ask on a plan that offers no sharing, though it says so', async () => {
  const none = {
    offered: false,
    required: false,
    title: '',
    disclosure: '',
    policyUrl: undefined,
    notice: 'Example doesn’t record your conversations on this plan.',
  };
  // The service promotes nothing with it; were it to, there would still be nothing to turn on.
  for (const promotion of [undefined, offer().promotion]) {
    base += 1;
    host([offer({ ...none, promotion })]);
    await act(async () => refreshSharing());
    await composer(vi.fn(), false);
    await settle();
    expect(chip()).toBeNull();
    await openMenu();
    await pick('kimi');
    expect(ask()).toBeNull();
    expect(container.querySelector('.model-offer-pill, .model-free')).toBeNull();
    expect(container.textContent).not.toContain(none.notice);
    expect(container.textContent).not.toMatch(/data sharing/i);
    expect(apply().disabled).toBe(false);
    await act(async () => apply().click());
    await settle();
    expect(choose).toHaveBeenLastCalledWith(
      'hosted/kimi',
      expect.anything(),
      null,
      expect.anything(),
    );
    // The composer's own list chooses at once, without opening the menu to ask.
    choose.mockClear();
    await act(async () => root.render(null));
    await openMenu(new DOMRect());
    await pick('kimi');
    expect(choose).toHaveBeenCalledTimes(1);
  }
  expect(calls('provider_sharing_set')).toEqual([]);
});

it('asks nothing once the account shares', async () => {
  host([offer({ enabled: true, asked: true })]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  expect(ask()).toBeNull();
  expect(apply().disabled).toBe(false);
});

it('clears a check given to words that changed, before Apply or as it answers', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  await act(async () => box().click());
  // New words arrive, as another view or a read in the background brings them.
  host([offer({ version: 4, title: 'New words from Hosted' })], {
    offer: offer({ version: 5 }),
    changed: true,
  });
  await act(async () => refreshSharing());
  expect(ask()!.querySelector('label')?.textContent).toBe('New words from Hosted');
  expect(box().checked).toBe(false);
  expect(ask()!.querySelector('[role="status"]')?.textContent).toContain(
    'changed since it was shown',
  );
  // Checked again, and the service refuses: its words changed once more.
  await act(async () => box().click());
  await act(async () => apply().click());
  await settle();
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'hosted-account', signIn: 1, enabled: true, version: 4 },
  ]);
  expect(choose).not.toHaveBeenCalled();
  expect(box().checked).toBe(false);
  expect(ask()!.querySelector('[role="status"]')).not.toBeNull();
});

it('asks a new sign-in afresh, though the last one checked the box', async () => {
  host([offer({ signIn: 1 })]);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  await act(async () => box().click());
  expect(box().checked).toBe(true);
  // Signed out and in again, perhaps as someone else, while the menu stood.
  host([offer({ signIn: 3 })]);
  await act(async () => refreshSharing());
  expect(box().checked).toBe(false);
});

it('says only that the choice was not saved, reports why, and chooses nothing', async () => {
  const failure = new Error('host went away');
  host([offer()], failure);
  await act(async () => refreshSharing());
  await openMenu();
  await pick('kimi');
  await act(async () => box().click());
  await act(async () => apply().click());
  await settle();
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Your choice was not saved. Try again.',
  );
  expect(report).toHaveBeenCalledWith(failure);
  expect(choose).not.toHaveBeenCalled();
  expect(apply().disabled).toBe(false);
});

it('no longer asks about data sharing among the Needs-you cards after a sign-in', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  await act(async () => root.render(<NoticeCards notices={[]} fail={vi.fn()} />));
  await settle();
  expect(container.textContent).toBe('');
});

it('keeps promoted models and sharing consent reachable when catalog listing is refused with sharing_required', async () => {
  const refusedConfig: Config = {
    ...defaultConfig,
    providers: [
      ...defaultConfig.providers,
      {
        id: 'refused-hosted',
        name: 'Hosted',
        preset: 'hosted',
        api: 'responses',
        baseUrl: 'https://refused-hosted.example/v1',
        credential: 'session:refused-account',
      },
    ],
  };
  const refusedOffer = offer({ account: 'refused-account' });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'models')
      return {
        models: [{ id: 'gpt-5.5', provider: 'openai', api: 'responses' }],
        errors: [{ endpoint: 'refused-hosted', error: 'sharing_required' }],
      };
    if (method === 'provider_presets') return PRESETS;
    if (method === 'provider_sharing')
      return { accounts: [refusedOffer.account], offers: [refusedOffer] };
    if (method === 'provider_sharing_set')
      return {
        offer: offer({ account: 'refused-account', enabled: true, asked: true, revision: 1 }),
        changed: false,
      };
    return undefined;
  });
  await act(async () => refreshSharing());
  // Ordinary menu open (no `select`): current model is on another provider and
  // the promoted provider's catalog listing failed with `sharing_required`.
  await act(async () => {
    root.render(
      <Palette
        config={refusedConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={vi.fn()}
      />,
    );
  });
  await settle();
  await pick('kimi');
  const items = [...container.querySelectorAll<HTMLElement>('#model-options > li')];
  expect(items[0].textContent).toBe('Launch offer');
  expect(items[1].textContent).toContain('kimi');
  expect(items[1].querySelector('.model-free')?.textContent).toBe('Free');
  expect(ask()).not.toBeNull();
  expect(box().checked).toBe(false);
  await act(async () => box().click());
  await act(async () => apply().click());
  await settle();
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'refused-account', signIn: 1, enabled: true, version: 3 },
  ]);
  expect(choose).toHaveBeenCalledTimes(1);
  expect(choose.mock.calls[0][0]).toBe('refused-hosted/kimi');
});

it('still shows promoted models from the offer when the catalog fetch rejects completely', async () => {
  const offlineConfig: Config = {
    ...defaultConfig,
    providers: [
      ...defaultConfig.providers,
      {
        id: 'offline-hosted',
        name: 'Hosted',
        preset: 'hosted',
        api: 'responses',
        baseUrl: 'https://offline-hosted.example/v1',
        credential: 'session:offline-account',
      },
    ],
  };
  const offlineOffer = offer({ account: 'offline-account' });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'models') throw new Error('sharing_required');
    if (method === 'provider_presets') return PRESETS;
    if (method === 'provider_sharing')
      return { accounts: [offlineOffer.account], offers: [offlineOffer] };
    return undefined;
  });
  await act(async () => refreshSharing());
  await act(async () => {
    root.render(
      <Palette
        config={offlineConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={vi.fn()}
      />,
    );
  });
  await settle();
  await pick('kimi');
  expect(ask()).not.toBeNull();
  expect(container.querySelector('.palette-selection-from')?.textContent).toBe('Hosted');
  expect(container.querySelector('.palette-selection-name')?.textContent).toBe('kimi');
});

it('does not duplicate promoted rows when the catalog already includes the model on a sibling provider', async () => {
  const multiConfig: Config = {
    ...defaultConfig,
    providers: [
      ...defaultConfig.providers,
      {
        id: 'multi-responses',
        name: 'Hosted',
        preset: 'hosted',
        api: 'responses',
        baseUrl: 'https://multi-hosted.example/v1',
        credential: 'session:multi-account',
      },
      {
        id: 'multi-messages',
        name: 'Hosted · Messages',
        preset: 'hosted',
        api: 'messages',
        baseUrl: 'https://multi-hosted.example/v1',
        credential: 'session:multi-account',
      },
    ],
  };
  const multiOffer = offer({ account: 'multi-account' });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'models')
      return {
        models: [
          { id: 'gpt-5.5', provider: 'openai', api: 'responses' },
          {
            id: 'multi-messages/kimi',
            model: 'kimi',
            provider: 'multi-messages',
            api: 'messages',
          },
        ],
        errors: [],
      };
    if (method === 'provider_presets') return PRESETS;
    if (method === 'provider_sharing')
      return { accounts: [multiOffer.account], offers: [multiOffer] };
    return undefined;
  });
  await act(async () => refreshSharing());
  await act(async () => {
    root.render(
      <Palette
        config={multiConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={vi.fn()}
      />,
    );
  });
  await settle();
  const kimiRows = [...container.querySelectorAll('[role="option"]')].filter((option) =>
    option.textContent?.includes('kimi'),
  );
  expect(kimiRows).toHaveLength(1);
});

it.each([
  { models: [], current: 'hosted/other', shown: false },
  { models: ['kimi'], current: 'hosted/kimi', shown: false },
  { models: ['kimi', 'maker/next'], current: 'hosted/maker/next', shown: false },
  { models: ['kimi', 'maker/next'], current: 'elsewhere/maker/next', shown: true },
])('offers $models only outside the promotion ($current)', async ({ models, current, shown }) => {
  host([offer({ promotion: { ...offer().promotion!, models } })]);
  await act(async () => refreshSharing());
  await act(async () => {
    root.render(<OfferChip config={config} current={current} linked={false} open={vi.fn()} />);
  });
  expect(!!container.querySelector('.composer-offer')).toBe(shown);
});

it('dismisses the composer chip only once a promoted row has actually been shown', async () => {
  host([offer()]);
  await act(async () => refreshSharing());
  // Opening the menu on a linked host shows no local promotions, so the local chip stays.
  await act(async () => {
    root.render(
      <>
        <div className="composer-controls">
          <OfferChip config={config} current="gpt-5.5" linked={false} open={vi.fn()} />
        </div>
        <Palette
          config={config}
          host="peer-host"
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={null}
          recent={[]}
          choose={choose}
          close={vi.fn()}
        />
      </>,
    );
  });
  await settle();
  expect(chip()!.textContent).toBe('Free KimiTry it');

  // Opening a local menu whose config has no provider for the offer's account
  // renders no promoted row and also keeps the chip.
  await act(async () => {
    root.render(
      <>
        <div className="composer-controls">
          <OfferChip config={config} current="gpt-5.5" linked={false} open={vi.fn()} />
        </div>
        <Palette
          config={defaultConfig}
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={null}
          recent={[]}
          choose={choose}
          close={vi.fn()}
        />
      </>,
    );
  });
  await settle();
  expect(chip()!.textContent).toBe('Free KimiTry it');

  // Once a local menu actually renders the promoted row, the chip is dismissed.
  await composer(vi.fn(), true);
  expect(chip()).toBeNull();
});
