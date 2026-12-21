// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from 'vitest';
import { SetupBack } from '../src/FirstRun';
import { SetupPresets } from '../src/HowItWorks';
import { DaemonCapabilities } from '../src/hooks';
import { Welcome, checkConnection, firstRunPatch } from '../src/Welcome';
import { resetLaunchOffersForTest } from '../src/launchOffer';
import { refreshSharing } from '../src/sharingOffers';
import type { ChatgptStatus } from '../src/ChatgptControls';
import { defaultConfig, type Config, type ProviderPreset, type SharingOffer } from '../src/types';

const native = vi.hoisted(() => ({
  status: null as unknown as ChatgptStatus,
  calls: [] as [string, Record<string, unknown> | undefined][],
  connect: (): Promise<unknown> => Promise.reject(new Error('Fixture provider: unreachable')),
  offer: (): Promise<unknown> => Promise.resolve({ shown: false }),
  sharing: (): Promise<SharingOffer[]> => Promise.resolve([]),
  save: vi.fn<() => Promise<unknown>>(),
  handlers: new Map<string, () => void>(),
  cancelFails: false,
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    native.calls.push([command, args]);
    if (command === 'sign_in_status') return { ...native.status };
    if (command === 'sign_in_begin') {
      native.status.pending = true;
      return null;
    }
    if (command === 'sign_in_cancel') {
      if (native.cancelFails) throw new Error('The sign-in could not be canceled.');
      native.status.pending = false;
      return null;
    }
    if (command === 'backend' && args?.method === 'welcome_connectivity') return native.connect();
    if (command === 'backend' && args?.method === 'provider_offer') return native.offer();
    if (command === 'backend' && args?.method === 'provider_sharing') {
      const offers = await native.sharing();
      return { accounts: offers.map((offer) => offer.account), offers };
    }
    if (command === 'backend' && args?.method === 'provider_sharing_set') return native.save();
    throw new Error(`unexpected command ${command}`);
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    native.handlers.set(event, handler);
    return () => native.handlers.delete(event);
  }),
}));

const hosted: ProviderPreset = {
  id: 'hosted',
  name: 'Hosted',
  description: 'A hosted service you sign in to.',
  connect: 'sign-in',
  signIn: 'hosted',
  oauth: { name: 'Hosted', issuer: 'https://auth.example/tenant', clientId: 'river-pilot' },
  default: false,
  firstRun: true,
  order: 1,
  providers: [
    {
      id: 'hosted',
      name: 'Hosted',
      api: 'responses',
      baseUrl: 'https://api.example/v1',
      auth: 'bearer',
      credential: 'session:hosted',
    },
  ],
};

const keyed: ProviderPreset = {
  id: 'keyed',
  name: 'Keyed',
  description: 'A provider you bring a key for.',
  connect: 'key',
  default: true,
  order: 2,
  providers: [
    {
      id: 'keyed',
      name: 'Keyed',
      api: 'responses',
      baseUrl: 'https://keyed.example/v1',
      auth: 'bearer',
      credential: 'env:KEYED_API_KEY',
    },
  ],
};

let container: HTMLDivElement;
let root: Root;
let props: {
  config: Config;
  presets: ProviderPreset[] | undefined;
  addProvider: Mock<() => void>;
  providers: Mock<() => void>;
  setUp: Mock<(patch: Record<string, unknown>) => Promise<void>>;
  startFirstThread: Mock<() => Promise<boolean>>;
  dismiss: Mock<() => Promise<void>>;
};

const settle = () =>
  act(async () => {
    for (let i = 0; i < 5; i++) await new Promise((resolve) => setTimeout(resolve, 0));
  });

/** A provider "Add provider" adds, beside the ones there were. */
const another = { ...keyed.providers[0], id: 'keyed-2', name: 'Keyed 2' };

const back = vi.fn();
/** The way back the step offers the window, as its Back button would take it. */
let wayBack: (() => void) | undefined;
const goBack = () => act(async () => wayBack!());
beforeEach(() => back.mockClear());

/** What the window's daemon says it answers; an older one names no `provider_offer`. */
let capabilities = ['provider_offer'];

async function render() {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <SetupPresets value={props.presets}>
          <SetupBack value={(way) => (wayBack = way)}>
            <Welcome
              config={props.config}
              presets={props.presets}
              addProvider={props.addProvider}
              providers={props.providers}
              setUp={props.setUp}
              startFirstThread={props.startFirstThread}
              dismiss={props.dismiss}
              back={back}
            />
          </SetupBack>
        </SetupPresets>
      </DaemonCapabilities>,
    ),
  );
  await settle();
}

const panel = () => container.querySelector('[aria-label="Welcome setup"]');
// The step's own buttons: How it works' are asked for by their labels.
const buttons = () => [...container.querySelectorAll<HTMLButtonElement>('.first-run-start button')];
const button = (text: string) => {
  const found = buttons().find((element) => element.textContent === text);
  if (!found) throw new Error(`no button ${text}: ${buttons().map((b) => b.textContent)}`);
  return found;
};
const click = async (text: string) => {
  await act(async () => button(text).click());
  await settle();
};
const heading = () => container.querySelector('h2')?.textContent;
const commands = (name: string) => native.calls.filter(([command]) => command === name);

beforeEach(async () => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  native.status = {
    signedIn: false,
    ready: false,
    requiresReauth: false,
    email: null,
    plan: null,
    pending: false,
    error: null,
  };
  native.cancelFails = false;
  native.connect = () => Promise.reject(new Error('Fixture provider: unreachable'));
  native.offer = () => Promise.resolve({ shown: false });
  native.sharing = async () => [];
  native.save.mockReset();
  await refreshSharing();
  native.calls = [];
  resetLaunchOffersForTest();
  native.handlers.clear();
  props = {
    config: { ...defaultConfig, providers: [...keyed.providers], signIns: {} },
    presets: [keyed, hosted],
    addProvider: vi.fn<() => void>(),
    providers: vi.fn<() => void>(),
    setUp: vi.fn<(patch: Record<string, unknown>) => Promise<void>>(async () => {}),
    startFirstThread: vi.fn<() => Promise<boolean>>(async () => true),
    dismiss: vi.fn(async () => {}),
  };
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

describe('first-run welcome', () => {
  it('offers each first-run sign-in, as the main button, beside your own providers', async () => {
    await render();
    expect(heading()).toBe('Connect a model');
    expect(container.querySelector('.first-run-what')?.textContent).toBe(
      'Use Hosted to connect to models, or use your own providers.',
    );
    expect(buttons().map((element) => element.textContent)).toEqual([
      'Sign in to Hosted',
      'Use your own providers',
      'Set up later',
    ]);
    // The sign-in is the step's main button and putting it off a quiet word; none takes the focus.
    expect(buttons().map((element) => element.className)).toEqual(['primary', 'setup-own', 'link']);
    for (const element of buttons()) expect(element.hasAttribute('autofocus')).toBe(false);
    expect(document.activeElement).toBe(document.body);
    expect(container.textContent).not.toContain('Check connection');
    // The choice has nothing to explain: no check's failure is shown on it.
    expect(container.querySelector('details, pre, .setup-said')).toBeNull();
  });

  it('promotes an offer its service vouches for only while the service says it is on', async () => {
    const offer = {
      badge: 'Launch offer',
      title: 'Free tokens',
      text: 'Sign in with a Hosted account and use its models at no cost.',
      serves: 'open models',
      url: 'https://auth.example/offer',
    };
    const offered = () =>
      container.querySelector('.first-run-start .setup-offer')?.getAttribute('aria-label');
    // Switched off at the service: no card, and the sign-in waits in the row as any other.
    props.presets = [keyed, { ...hosted, offer }];
    await render();
    expect(offered()).toBeUndefined();
    expect(buttons().map((element) => element.textContent)).toEqual([
      'Sign in to Hosted',
      'Use your own providers',
      'Set up later',
    ]);
    expect(container.querySelector('.first-run-what')?.textContent).toBe(
      'Use Hosted to connect to models, or use your own providers.',
    );
    expect(
      native.calls.filter(
        ([command, args]) => command === 'backend' && args?.method === 'provider_offer',
      ),
    ).toEqual([['backend', { method: 'provider_offer', params: { preset: 'hosted' } }]]);

    // A daemon that cannot say, as one without `provider_offer`, shows none either.
    act(() => root.unmount());
    root = createRoot(container);
    resetLaunchOffersForTest();
    native.offer = () => Promise.reject(new Error('Unknown backend operation: provider_offer'));
    await render();
    expect(offered()).toBeUndefined();

    // On at the service: its card, as an offer of the preset's own shows.
    act(() => root.unmount());
    root = createRoot(container);
    resetLaunchOffersForTest();
    native.offer = () => Promise.resolve({ shown: true });
    await render();
    expect(offered()).toBe('Free tokens');
    expect(container.querySelector('.first-run-what')?.textContent).toBe(
      'Use Hosted to connect to open models, or use your own providers.',
    );
  });

  it.each([
    { models: ['a/one', 'b/two', 'a/one'], names: ['one', 'two'] },
    { models: ['a/one', 'b/one'], names: ['a/one', 'b/one'] },
  ])('shows distinct model names for $models in the offer', async ({ models, names }) => {
    const offer = {
      badge: 'Launch offer',
      title: 'Free access',
      text: 'Sign up.',
      url: 'https://auth.example/offer',
    };
    props.presets = [keyed, { ...hosted, offer }];
    native.offer = async () => ({ shown: true, models });
    await render();
    const pills = container.querySelectorAll('.setup-offer-models li[data-free]');
    expect([...pills].map((pill) => pill.firstChild?.textContent)).toEqual(names);
  });

  it.each([
    { models: ['a/x', 'b/y'], title: 'Free One', subline: '+ Two', pills: ['One', 'Two'] },
    { models: ['a/x', 'c/other'], title: 'Free One', pills: ['One', 'other'] },
    { models: ['b/y'], title: 'Free access', pills: ['Two'] },
    { models: undefined, title: 'Free access', pills: [] },
  ])(
    'features only models in the live offer: $models',
    async ({ models, title, subline, pills }) => {
      const offer = {
        badge: 'Launch offer',
        title: 'Free access',
        text: 'Sign up.',
        url: 'https://auth.example/offer',
        modelNames: [
          { id: 'a/x', name: 'One' },
          { id: 'b/y', name: 'Two' },
        ],
      };
      props.presets = [keyed, { ...hosted, offer }];
      native.offer = async () => ({ shown: true, models });
      await render();
      expect(container.querySelector('.setup-offer-title')?.textContent).toBe(title);
      expect(container.querySelector('.how-promo-headline')?.textContent).toBe(title);
      expect(container.querySelector('.how-promo-subline')?.textContent).toBe(subline);
      const free = container.querySelectorAll('.setup-offer-models li[data-free]');
      expect([...free].map((pill) => pill.firstChild?.textContent)).toEqual(pills);
    },
  );

  it('keeps the sign-in in its own card, without the offer, while the offer is off', async () => {
    const offer = {
      badge: 'Launch offer',
      title: 'Free tokens',
      text: 'Sign in with a Hosted account and use its models at no cost.',
      cta: 'Continue with Hosted',
      url: 'https://auth.example/offer',
      ground: ['#0a1433', '#183584'],
      models: [{ name: 'Open', free: true }],
      off: { title: 'Open models, on Hosted', text: 'Sign in to use the models Hosted serves.' },
    };
    const card = () => container.querySelector('.first-run-start .setup-offer');
    const plain = () => {
      expect(card()?.getAttribute('aria-label')).toBe('Open models, on Hosted');
      expect(card()?.querySelector('.setup-offer-text')?.textContent).toBe(offer.off.text);
      expect(card()?.hasAttribute('data-branded')).toBe(true);
      expect(card()?.querySelector('.setup-offer-badge')).toBeNull();
      expect(card()?.querySelector('.setup-offer-models')).toBeNull();
      expect(card()?.textContent).not.toContain('Free');
      expect([...card()!.querySelectorAll('button')].map((each) => each.textContent)).toEqual([
        'Continue with Hosted',
      ]);
      // Its sign-in is in the card, not in the row as well.
      expect(buttons().map((element) => element.textContent)).toEqual([
        'Continue with Hosted',
        'Use your own providers',
        'Set up later',
      ]);
    };
    // While the service has not said: the card without the offer.
    let answer!: (said: unknown) => void;
    native.offer = () => new Promise((resolve) => (answer = resolve));
    props.presets = [keyed, { ...hosted, offer }];
    await render();
    plain();
    // Off: still without it.
    await act(async () => answer({ shown: false }));
    await settle();
    plain();

    // On: the offer, in the same card.
    act(() => root.unmount());
    root = createRoot(container);
    resetLaunchOffersForTest();
    native.offer = () => Promise.resolve({ shown: true });
    await render();
    expect(card()?.getAttribute('aria-label')).toBe('Free tokens');
    expect(card()?.querySelector('.setup-offer-badge')?.textContent).toBe('Launch offer');
    expect(card()?.querySelector('.setup-offer-models')).not.toBeNull();
  });

  it('promotes what signing up gives in a card of its own, the sign-in in it', async () => {
    await render();
    expect(container.querySelector('.setup-offer')).toBeNull();
    const offer = {
      badge: 'Launch offer',
      title: 'Free tokens',
      text: 'Sign in with a Hosted account and use its models at no cost.',
    };
    props.presets = [keyed, { ...hosted, offer }];
    await render();
    const card = container.querySelector('.setup-offer')!;
    expect(card.getAttribute('aria-label')).toBe(offer.title);
    expect(card.querySelector('.setup-offer-badge')?.textContent).toBe(offer.badge);
    expect(card.querySelector('.setup-offer-title')?.textContent).toBe(offer.title);
    expect(card.querySelector('.setup-offer-text')?.textContent).toBe(offer.text);
    expect(card.querySelector('.setup-offer-models')).toBeNull();
    props.presets = [
      keyed,
      {
        ...hosted,
        offer: { ...offer, models: [{ name: 'Open', free: true }, { name: 'Closed' }] },
      },
    ];
    await render();
    expect(
      [...container.querySelectorAll('.setup-offer-models li')].map((each) => [
        each.firstChild?.textContent,
        each.hasAttribute('data-free'),
        each.querySelector('span')?.textContent ?? null,
      ]),
    ).toEqual([
      ['Open', true, 'Free'],
      ['Closed', false, null],
    ]);
    expect(container.querySelector('.first-run-what')?.textContent).toBe(
      'Use Hosted to connect to models, or use your own providers.',
    );
    expect([...card.querySelectorAll('button')].map((each) => each.textContent)).toEqual([
      'Sign in to Hosted',
    ]);
    expect(card.querySelector('button')!.className).toBe('primary');
    // An "or" between it and the other ways, which stay in the row under it.
    expect(card.nextElementSibling?.getAttribute('role')).toBe('separator');
    expect(card.nextElementSibling?.textContent).toBe('or');
    expect([...container.querySelectorAll('.row button')].map((each) => each.textContent)).toEqual([
      'Use your own providers',
      'Set up later',
    ]);
    // Its own call to action, where it gives one, and what it connects to.
    props.presets = [
      keyed,
      { ...hosted, offer: { ...offer, cta: 'Sign up / Sign in', serves: 'open models' } },
    ];
    await render();
    expect(container.querySelector('.first-run-what')?.textContent).toBe(
      'Use Hosted to connect to open models, or use your own providers.',
    );
    expect(
      [...container.querySelectorAll('.setup-offer button')].map((each) => each.textContent),
    ).toEqual(['Sign up / Sign in']);
    props.presets = [keyed, { ...hosted, offer }];
    await render();
    await click('Sign in to Hosted');
    expect(props.setUp).toHaveBeenCalled();
  });

  it('promotes no offer from a daemon too old to ask its service, whose presets name none to ask', async () => {
    // An older daemon's preset: its offer as it was before `url` and `off`.
    const offer = {
      badge: 'Launch offer',
      title: 'Free tokens',
      text: 'Sign in with a Hosted account and use its models at no cost.',
    };
    capabilities = [];
    try {
      props.presets = [keyed, { ...hosted, offer }];
      await render();
      expect(container.querySelector('.setup-offer-badge')).toBeNull();
      expect(container.textContent).not.toContain(offer.text);
      expect(
        native.calls.filter(
          ([command, args]) => command === 'backend' && args?.method === 'provider_offer',
        ),
      ).toEqual([]);
    } finally {
      capabilities = ['provider_offer'];
    }
  });

  it('goes back from the window’s Back: a step of the wizard from the choice, to the choice from a check', async () => {
    await render();
    await goBack();
    expect(back).toHaveBeenCalledOnce();
    await click('Use your own providers');
    // Looking at what there is chooses nothing.
    expect(heading()).toBe('Connect a model');
    // A provider added there is checked, and Back from its check is back to the choice.
    let answer: (value: { provider: string }) => void = () => {};
    native.connect = () => new Promise((resolve) => (answer = resolve));
    props.config = { ...props.config, providers: [...props.config.providers, another] };
    await render();
    expect(heading()).toBe('Getting you online…');
    // The check runs on its own: there is nothing to press while it does.
    expect(buttons()).toEqual([]);
    await goBack();
    expect(heading()).toBe('Connect a model');
    expect(back).toHaveBeenCalledOnce();
    answer({ provider: 'keyed' });
  });

  it('leads your own providers with the logos of the first providers one brings a key for', async () => {
    await render();
    expect(container.querySelector('.setup-own .setup-facepile')).toBeNull();
    const logo = (id: string, order: number) => ({
      ...keyed,
      id,
      name: id,
      order,
      icon: `M${order} 0h1v1h-1Z`,
    });
    props.presets = [
      hosted,
      logo('fourth', 4),
      logo('first', 1),
      logo('third', 3),
      logo('second', 2),
    ];
    await render();
    const pile = container.querySelector('.setup-own .setup-facepile')!;
    expect(pile.getAttribute('aria-hidden')).toBe('true');
    expect([...pile.querySelectorAll('path')].map((path) => path.getAttribute('d'))).toEqual([
      'M1 0h1v1h-1Z',
      'M2 0h1v1h-1Z',
      'M3 0h1v1h-1Z',
    ]);
    expect(button('Use your own providers')).toBeDefined();
  });

  it('offers only your own providers while no first-run preset is known', async () => {
    props.presets = undefined;
    await render();
    expect(buttons().map((element) => element.textContent)).toEqual([
      'Use your own providers',
      'Set up later',
    ]);
  });

  it('opens Add provider for your own providers, and checks the connection once one is added', async () => {
    await render();
    const offered = buttons().map((element) => element.textContent);
    await click('Use your own providers');
    expect(props.addProvider).toHaveBeenCalledTimes(1);
    expect(props.providers).not.toHaveBeenCalled();
    expect(props.setUp).not.toHaveBeenCalled();
    // Opened and closed again with nothing added: the choice stands, and nothing has failed.
    expect(heading()).toBe('Connect a model');
    expect(buttons().map((element) => element.textContent)).toEqual(offered);
    native.connect = async () => ({ provider: 'keyed' });
    props.config = { ...props.config, providers: [...props.config.providers, another] };
    await render();
    expect(heading()).toBe('You’re ready.');
    expect(props.dismiss).not.toHaveBeenCalled();
    await click('Start first thread');
    expect(props.startFirstThread).toHaveBeenCalledExactlyOnceWith();
    expect(props.dismiss).toHaveBeenCalledTimes(1);
  });

  const sharing: SharingOffer = {
    account: 'hosted',
    name: 'Hosted',
    signIn: 4,
    subject: 'subject',
    epoch: 'fresh',
    offered: true,
    enabled: false,
    asked: false,
    version: 3,
    revision: 0,
    title: 'Share your conversations',
    disclosure: 'The full disclosure.',
    policyUrl: 'https://policy.example/sharing',
  };
  const checkbox = () => container.querySelector<HTMLInputElement>('.sharing-switch input')!;
  async function signIn() {
    await render();
    await click('Sign in to Hosted');
    const probe = vi.fn(async () => ({ provider: 'hosted' }));
    native.connect = probe;
    Object.assign(native.status, { signedIn: true, ready: true, pending: false });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    return probe;
  }

  it('waits for the signed-in account and a confirmed choice before checking inference', async () => {
    let read!: (offers: SharingOffer[]) => void;
    native.sharing = () => new Promise((resolve) => (read = resolve));
    const probe = await signIn();
    expect(probe).not.toHaveBeenCalled();
    expect(heading()).not.toBe('You’re ready.');
    await act(async () => read([sharing]));
    expect(heading()).toBe('Data sharing');
    expect(checkbox().checked).toBe(false);
    expect(container.textContent).toContain(sharing.title);
    expect(container.textContent).toContain(sharing.disclosure);
    expect(container.querySelector('a')?.href).toBe(sharing.policyUrl);
    expect(native.save).not.toHaveBeenCalled();
    let saved!: (answer: unknown) => void;
    native.save.mockReturnValue(new Promise((resolve) => (saved = resolve)));
    await act(async () => checkbox().click());
    expect(checkbox().disabled).toBe(true);
    expect(button('Set up later').disabled).toBe(true);
    expect(probe).not.toHaveBeenCalled();
    expect(
      commands('backend').filter(([, args]) => args?.method === 'provider_sharing_set'),
    ).toEqual([
      [
        'backend',
        {
          method: 'provider_sharing_set',
          params: {
            account: 'hosted',
            enabled: true,
            signIn: 4,
            version: 3,
            epoch: 'fresh',
            subject: 'subject',
          },
        },
      ],
    ]);
    await act(async () =>
      saved({ offer: { ...sharing, enabled: true, revision: 1 }, changed: false }),
    );
    expect(probe).toHaveBeenCalledTimes(1);
    expect(heading()).toBe('You’re ready.');
    await click('Start first thread');
    expect(props.startFirstThread).toHaveBeenCalledTimes(1);
    expect(props.dismiss).toHaveBeenCalledTimes(1);
  });

  it.each([
    { alongside: 'no other provider', others: [] },
    { alongside: 'another working provider', others: keyed.providers },
    {
      alongside: 'another account that requires sharing',
      others: [{ ...hosted.providers[0], id: 'other', credential: 'session:other' }],
    },
  ])('asks for the default account on reopen alongside $alongside', async ({ others }) => {
    props.config = {
      ...props.config,
      defaultModel: 'hosted/model',
      providers: [...others, ...hosted.providers],
    };
    native.sharing = async () => [{ ...sharing, account: 'other', title: 'Other offer' }, sharing];
    const probe = vi.fn(async () => ({ provider: 'hosted' }));
    native.connect = probe;
    await render();
    expect(checkbox().checked).toBe(false);
    expect(container.textContent).toContain(sharing.title);
    expect(probe).not.toHaveBeenCalled();
    expect(props.startFirstThread).not.toHaveBeenCalled();
  });

  it('shows the offer for a session added alongside a keyed provider', async () => {
    await render();
    await click('Use your own providers');
    props.config = { ...props.config, providers: [...keyed.providers, ...hosted.providers] };
    native.sharing = async () => [sharing];
    const probe = vi.fn(async () => ({ provider: 'keyed' }));
    native.connect = probe;
    await render();
    expect(checkbox().checked).toBe(false);
    expect(probe).not.toHaveBeenCalled();
  });

  it('lets the user leave sharing off without sending anything', async () => {
    native.sharing = async () => [{ ...sharing, required: true }];
    const probe = await signIn();
    expect(container.textContent).toContain('Settings → Privacy');
    await click('Set up later');
    expect(native.save).not.toHaveBeenCalled();
    expect(probe).not.toHaveBeenCalled();
    expect(props.startFirstThread).not.toHaveBeenCalled();
    expect(props.dismiss).toHaveBeenCalledTimes(1);
  });

  it('keeps the choice open after a failed save and checks only after a retry', async () => {
    native.sharing = async () => [sharing];
    native.save
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValueOnce({ offer: { ...sharing, enabled: true }, changed: false });
    const probe = await signIn();
    await act(async () => checkbox().click());
    expect(checkbox().checked).toBe(false);
    expect(probe).not.toHaveBeenCalled();
    await act(async () => checkbox().click());
    expect(probe).toHaveBeenCalledTimes(1);
  });

  it.each([{ enabled: true }, { required: false }])('does not ask again for %o', async (state) => {
    native.sharing = async () => [{ ...sharing, ...state }];
    const probe = await signIn();
    expect(probe).toHaveBeenCalledTimes(1);
    expect(heading()).toBe('You’re ready.');
    expect(native.save).not.toHaveBeenCalled();
  });

  it('allows a first thread after a failed check without claiming the connection works', async () => {
    native.connect = () =>
      Promise.reject(new Error('No provider is ready. hosted: not_live (after 4 attempts)'));
    await render();
    await click('Sign in to Hosted');
    Object.assign(native.status, { signedIn: true, ready: true, pending: false });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    expect(heading()).toBe('Start a thread');
    // Why the check failed is not shown: a thread says itself what is wrong.
    expect(container.querySelector('details, pre, .setup-said')).toBeNull();
    expect(container.textContent).not.toContain('not_live');
    expect(container.textContent).not.toContain('couldn’t connect');
    expect(buttons().map((element) => element.textContent)).toEqual(['Start first thread']);
    // A provider added that does not answer goes on as well.
    await act(async () => root.unmount());
    root = createRoot(container);
    props.config = { ...props.config, providers: [...props.config.providers, another] };
    await render();
    await click('Use your own providers');
    props.config = {
      ...props.config,
      providers: [...props.config.providers, { ...another, id: 'keyed-3' }],
    };
    await render();
    expect(heading()).toBe('Start a thread');
  });

  it('sets a first-run sign-in up, opens the browser once, and finishes when it answers', async () => {
    await render();
    await click('Sign in to Hosted');
    expect(props.setUp).toHaveBeenCalledTimes(1);
    expect(props.setUp.mock.calls[0][0]).toEqual({
      signIns: { hosted: hosted.oauth },
      providers: [...hosted.providers, ...keyed.providers],
    });
    expect(commands('sign_in_begin')).toEqual([['sign_in_begin', { account: 'hosted' }]]);
    expect(heading()).toBe('Check your browser.');
    expect(buttons().map((element) => element.textContent)).toEqual(['Cancel']);
    // The browser answers; the account is ready and a provider now answers.
    Object.assign(native.status, { signedIn: true, ready: true, pending: false });
    native.connect = async () => ({ provider: 'hosted' });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    expect(commands('sign_in_begin')).toHaveLength(1);
    expect(heading()).toBe('You’re ready.');
    await click('Start first thread');
    expect(props.startFirstThread).toHaveBeenCalledExactlyOnceWith();
    expect(props.dismiss).toHaveBeenCalledTimes(1);
  });

  it('uses the remaining River Pilot account after the original was removed', async () => {
    props.presets = [
      {
        ...hosted,
        billing: { accountUrl: 'https://hosted.example/account', product: 'river_pilot' },
      },
    ];
    props.config = {
      ...props.config,
      providers: [{ ...hosted.providers[0], preset: hosted.id, credential: 'session:hosted-alt' }],
      signIns: { 'hosted-alt': hosted.oauth! },
    };
    await render();
    await click('Sign in to Hosted');
    expect(props.setUp).not.toHaveBeenCalled();
    expect(commands('sign_in_begin')).toEqual([['sign_in_begin', { account: 'hosted-alt' }]]);
  });

  it('keeps a failed sign-in on its own step, with a retry and a way back', async () => {
    await render();
    await click('Sign in to Hosted');
    Object.assign(native.status, { pending: false, error: 'The sign-in was refused.' });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    expect(heading()).toBe('Let’s try again.');
    expect(container.querySelector('.setup-said')?.textContent).toBe('The sign-in was refused.');
    expect(container.querySelector('details, pre')).toBeNull();
    expect(buttons().map((element) => element.textContent)).toEqual(['Sign in to Hosted']);
    await goBack();
    expect(heading()).toBe('Connect a model');
  });

  it('rejoins a sign-in already under way without starting another when it fails', async () => {
    native.status.pending = true;
    await render();
    await click('Sign in to Hosted');
    expect(heading()).toBe('Check your browser.');
    Object.assign(native.status, { pending: false, error: 'The sign-in was canceled.' });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    expect(commands('sign_in_begin')).toEqual([]);
    expect(heading()).toBe('Let’s try again.');
    await click('Sign in to Hosted');
    expect(commands('sign_in_begin')).toHaveLength(1);
  });

  it('goes back to the choice when a pending sign-in is canceled', async () => {
    await render();
    await click('Sign in to Hosted');
    await click('Cancel');
    expect(commands('sign_in_cancel')).toHaveLength(1);
    expect(heading()).toBe('Connect a model');
  });

  it('stays on a pending sign-in, and says why, when canceling it fails', async () => {
    native.cancelFails = true;
    await render();
    await click('Sign in to Hosted');
    await click('Cancel');
    expect(commands('sign_in_cancel')).toHaveLength(1);
    expect(heading()).toBe('Check your browser.');
    expect(container.querySelector('.setup-said')?.textContent).toBe(
      'Error: The sign-in could not be canceled.',
    );
    expect(buttons().map((element) => element.textContent)).toEqual(['Cancel']);
  });

  it('is busy while a sign-in is pending, even after the connection check failed', async () => {
    await render();
    expect(panel()?.getAttribute('aria-busy')).toBe('false');
    await click('Sign in to Hosted');
    // The background check has already failed; the browser step is still
    // under way.
    expect(heading()).toBe('Check your browser.');
    expect(panel()?.getAttribute('aria-busy')).toBe('true');
    Object.assign(native.status, { pending: false, error: 'The sign-in was refused.' });
    await act(async () => native.handlers.get('river-pilot-sign-in')?.());
    await settle();
    expect(heading()).toBe('Let’s try again.');
    expect(panel()?.getAttribute('aria-busy')).toBe('false');
  });

  it('saves only providers that are set up when a first-run sign-in is chosen', async () => {
    // A fresh install whose environment sets no key: the host lists none,
    // and signing in saves the sign-in's providers alone.
    props.config = { ...defaultConfig, providers: [], signIns: {} };
    await render();
    await click('Sign in to Hosted');
    expect(props.setUp.mock.calls[0][0]).toEqual({
      signIns: { hosted: hosted.oauth },
      providers: hosted.providers,
    });
    expect(firstRunPatch(hosted, props.config)).toEqual({
      signIns: { hosted: hosted.oauth },
      providers: hosted.providers,
    });
  });

  it('looks at the providers on a fresh install without leaving the choice, and can put it off', async () => {
    props.config = { ...defaultConfig, providers: [], signIns: {} };
    native.connect = () =>
      Promise.reject(new Error('No provider is ready. default: No model provider is configured'));
    await render();
    await click('Use your own providers');
    expect(props.addProvider).toHaveBeenCalledTimes(1);
    expect(props.providers).not.toHaveBeenCalled();
    expect(props.setUp).not.toHaveBeenCalled();
    // Nothing added: nothing has failed, and nothing of the check's own is shown.
    expect(heading()).toBe('Connect a model');
    expect(container.querySelector('details, pre')).toBeNull();
    expect(container.textContent).not.toContain('No model provider');
    // Setup still ends when asked, to add a provider later.
    await click('Set up later');
    expect(props.dismiss).toHaveBeenCalledTimes(1);
  });

  it('adds nothing a first-run sign-in already has', () => {
    const config = {
      ...defaultConfig,
      providers: [...hosted.providers, ...keyed.providers],
      signIns: { hosted: hosted.oauth! },
    };
    expect(firstRunPatch(hosted, config)).toEqual({});
    expect(firstRunPatch(hosted, { ...config, signIns: {} })).toEqual({
      signIns: { hosted: hosted.oauth },
    });
  });

  it('bounds a stalled request and permits a subsequent successful check', async () => {
    vi.useFakeTimers();
    const pending = checkConnection(() => new Promise(() => {}), 100);
    const failed = expect(pending).rejects.toThrow(/timed out/);
    await vi.advanceTimersByTimeAsync(100);
    await failed;
    await expect(checkConnection(async () => ({ provider: 'fixture' }))).resolves.toEqual({
      provider: 'fixture',
    });
    expect(vi.getTimerCount()).toBe(0);
  });

  it('preserves provider failures for diagnostics and clears the deadline', async () => {
    vi.useFakeTimers();
    const failure = new Error('Provider refused inference');
    await expect(checkConnection(() => Promise.reject(failure))).rejects.toBe(failure);
    expect(vi.getTimerCount()).toBe(0);
  });
});
