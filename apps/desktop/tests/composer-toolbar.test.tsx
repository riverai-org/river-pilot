// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { HostSegment } from '../src/HostSegment';
import { ModelOfferPill } from '../src/ProviderSharing';
import { RoutePrivacyIndicator } from '../src/ProviderWallet';
import { setHostsForTest } from '../src/hosts';
import { defaultConfig, type Config, type SharingOffer, type Thread } from '../src/types';

const mocked = vi.hoisted(() => ({
  offers: [] as SharingOffer[],
}));

vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  backend: vi.fn(async () => undefined),
}));
vi.mock('../src/sharingOffers', () => ({
  useSharingOffers: () => mocked.offers,
  useProviderSharing: () => mocked.offers,
  refreshSharing: vi.fn(async () => {}),
}));

let container: HTMLDivElement;
let root: Root;
let style: HTMLStyleElement;

const thread = {
  id: 'narrow-thread',
  host: 'mac',
  model: 'hosted/claude-opus-4-6-extended-context',
  effort: 'high',
  privacyLocked: true,
  untitled: true,
} as Thread;

const offer: SharingOffer = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 1,
  offered: true,
  enabled: false,
  version: 1,
  revision: 0,
  title: 'Share traces',
  disclosure: 'Disclosure',
  policyUrl: 'https://example.com/privacy',
  asked: false,
  promotion: {
    title: 'Free Kimi 3.1 Pro',
    label: 'Launch offer',
    text: 'Try it free',
    models: ['kimi-3.1-pro'],
  },
};

const config: Config = {
  ...defaultConfig,
  providers: [
    ...defaultConfig.providers,
    {
      id: 'hosted',
      name: 'Hosted API',
      api: 'responses',
      baseUrl: 'https://models.example.com/v1',
      auth: 'bearer',
      credential: 'session:hosted',
    },
  ],
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  setHostsForTest({
    self: { id: 'mac', name: 'ada-workstation-pro' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 24 }],
    config: {
      defaultHost: '',
      hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }],
    },
  });
  mocked.offers = [offer];
  style = document.createElement('style');
  style.textContent = ['style.css', 'composer.css']
    .map((file) => readFileSync(`${import.meta.dirname}/../src/${file}`, 'utf8'))
    .join('\n');
  document.head.append(style);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  style.remove();
  mocked.offers = [];
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Composer top toolbar controls', () => {
  it('keeps accessibility labels, tooltips, and icon-collapse elements on every toolbar control', () => {
    const pickOffer = vi.fn();

    act(() =>
      root.render(
        <section className="composer">
          <div className="composer-controls">
            <button className="model-button" aria-label="Model">
              <span className="model-button-content">
                <span className="model-button-name">Claude Opus 4.6 (1M context)</span>
                <small className="model-button-effort">xhigh</small>
              </span>
            </button>
            <HostSegment thread={thread} config={config} />
            <RoutePrivacyIndicator thread={thread} config={config} linked={false} />
            <span className="composer-offer">
              <ModelOfferPill offer={offer} picked={false} use={pickOffer} />
            </span>
          </div>
        </section>,
      ),
    );

    const composer = container.querySelector<HTMLElement>('.composer')!;
    const controls = container.querySelector<HTMLElement>('.composer-controls')!;
    const modelButton = container.querySelector<HTMLButtonElement>('.model-button')!;
    const modelName = container.querySelector<HTMLElement>('.model-button-name')!;
    const hostAnchor = container.querySelector<HTMLElement>('.host-menu-anchor')!;
    const hostButton = container.querySelector<HTMLButtonElement>('button[aria-label="Host"]')!;
    const hostName = container.querySelector<HTMLElement>('.host-button-name')!;
    const hostGlyph = container.querySelector<SVGSVGElement>('.host-button-glyph')!;
    const privacy = container.querySelector<HTMLElement>('.route-privacy-pill')!;
    const privacyIcon = container.querySelector<SVGSVGElement>('.route-privacy-icon')!;
    const privacyLabel = container.querySelector<HTMLElement>('.route-privacy-label')!;
    const offerButton = container.querySelector<HTMLButtonElement>('.model-offer-pill')!;
    const offerTitle = container.querySelector<HTMLElement>('.model-offer-title')!;

    // Accessibility labels and tooltips survive icon-only narrow collapse.
    expect(hostButton.getAttribute('aria-label')).toBe('Host');
    expect(hostButton.title).toContain('ada-workstation-pro');
    expect(hostGlyph.getAttribute('aria-hidden')).toBe('true');
    expect(privacy.getAttribute('aria-label')).toBe('Hosted API · private');
    expect(privacy.title).toContain('stay private');
    expect(privacyIcon.getAttribute('aria-hidden')).toBe('true');
    expect(privacyLabel.textContent).toBe('Hosted API · private');
    expect(offerButton.getAttribute('aria-label')).toBe('Free Kimi 3.1 Pro — Try it');
    expect(offerButton.title).toBe('Free Kimi 3.1 Pro — Try it');
    expect(offerTitle.textContent).toBe('Free Kimi 3.1 Pro');
    expect(offerButton.textContent).toBe('Free Kimi 3.1 ProTry it');

    // Offer button stays interactive.
    act(() => offerButton.click());
    expect(pickOffer).toHaveBeenCalledOnce();

    // Base layout styles enforce single-row shrinking and ellipsis truncation, model first.
    expect(getComputedStyle(composer).containerType || composer.style.containerType).toBeDefined();
    expect(getComputedStyle(controls).minWidth).toBe('0px');
    expect(getComputedStyle(modelButton).minWidth).toBe('0px');
    expect(Number(getComputedStyle(modelButton).flexShrink)).toBeGreaterThan(
      Number(getComputedStyle(hostAnchor).flexShrink),
    );
    for (const label of [modelName, hostName, privacyLabel, offerTitle]) {
      const computed = getComputedStyle(label);
      expect(computed.overflow).toBe('hidden');
      expect(computed.textOverflow).toBe('ellipsis');
      expect(computed.whiteSpace).toBe('nowrap');
    }
    expect(getComputedStyle(hostButton).whiteSpace).toBe('nowrap');
  });

  it('shows only Free in the badge and keeps sharing details accessible', () => {
    mocked.offers = [{ ...offer, enabled: true }];
    const choose = (model: string) =>
      act(() =>
        root.render(
          <RoutePrivacyIndicator
            thread={{ ...thread, model, privacyLocked: false }}
            config={config}
            linked={false}
          />,
        ),
      );
    // A model the offer does not cover is shared too, but is not called free.
    choose(thread.model);
    expect(container.querySelector('.route-privacy-pill')?.textContent).toBe('Data sharing on');
    choose('hosted/kimi-3.1-pro');
    const pill = container.querySelector<HTMLElement>('.route-privacy-pill')!;
    expect(pill.dataset.privacy).toBe('shared');
    expect(pill.getAttribute('aria-label')).toBe('Free · Data sharing on');
    expect(pill.title).toContain('data sharing');
    expect(pill.querySelector('.route-privacy-dot')).not.toBeNull();
    expect(pill.querySelector('.route-privacy-icon')).toBeNull();
    expect(pill.textContent).toBe('Free');
  });

  it('goes by the model’s own terms before the model menu has opened', async () => {
    mocked.offers = [{ ...offer, enabled: true }];
    vi.mocked(backend).mockImplementation(async (method: string) =>
      method === 'models'
        ? {
            models: [
              { id: 'hosted/kimi-3.1-pro', billingMode: 'payg' as const },
              { id: 'hosted/badged', badge: 'Free', billingMode: 'included' as const },
            ].map(({ id, ...terms }) => ({
              id,
              provider: 'hosted',
              api: 'responses',
              offer: { requiresTraceSharing: false, isFree: false, isPromo: false, ...terms },
            })),
            errors: [],
          }
        : undefined,
    );
    const shown = async (model: string) => {
      await act(async () =>
        root.render(
          <RoutePrivacyIndicator
            thread={{ ...thread, model, privacyLocked: false }}
            // Give this catalog its own cache key.
            config={{
              ...config,
              providers: config.providers.map((p) => ({ ...p, name: `${p.name} terms` })),
            }}
          />,
        ),
      );
      await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
      return container.querySelector('.route-privacy-pill')?.textContent;
    };
    expect(await shown('hosted/kimi-3.1-pro')).toBeUndefined();
    expect(await shown('hosted/badged')).toBe('Free');
  });

  it('drops Free once the model’s promotion ends, with nothing else changing', async () => {
    vi.useFakeTimers();
    try {
      mocked.offers = [{ ...offer, enabled: true }];
      const id = 'hosted/promoted';
      const ends = Date.now() + 60_000;
      const models = [
        {
          id,
          provider: 'hosted',
          api: 'responses',
          offer: {
            badge: 'Free',
            billingMode: 'included',
            requiresTraceSharing: true,
            isFree: false,
            isPromo: true,
            promoEndsAtMs: ends,
          },
        },
      ];
      vi.mocked(backend).mockImplementation(async (method: string) =>
        method === 'models' ? { models, errors: [] } : undefined,
      );
      const timed = {
        ...config,
        providers: config.providers.map((p) => ({ ...p, name: `${p.name} timed` })),
      };
      const open = { ...thread, model: id, privacyLocked: false };
      await act(async () => root.render(<RoutePrivacyIndicator thread={open} config={timed} />));
      const pill = () => container.querySelector('.route-privacy-pill')?.textContent;
      await act(async () => vi.advanceTimersByTimeAsync(30_000));
      expect(pill()).toBe('Free');
      await act(async () => vi.advanceTimersByTimeAsync(60_000));
      expect(pill()).toBe('Data sharing on');
    } finally {
      vi.useRealTimers();
    }
  });

  it('asks only the service that says whether use is recorded again, as turns run and while none does', async () => {
    vi.useFakeTimers();
    mocked.offers = [{ ...offer, enabled: true }];
    const row = (provider: string, recorded?: boolean) => ({
      id: `${provider}/pooled`,
      provider,
      api: 'responses',
      offer: {
        badge: 'Free',
        billingMode: 'included_with_payg',
        requiresTraceSharing: true,
        isFree: false,
        isPromo: false,
        recorded,
      },
    });
    let recorded: boolean | undefined = true;
    const asked: unknown[] = [];
    let slow = Promise.resolve();
    vi.mocked(backend).mockImplementation(async (method: string, params?: unknown) => {
      if (method !== 'models') return undefined;
      asked.push(params);
      const { provider } = params as { provider?: string };
      if (!provider) await slow;
      // The daemon's kept list is from before the plan's period began again.
      return provider
        ? { models: [row(provider, recorded)], errors: [] }
        : { models: [row('hosted', false), row('older')], errors: [] };
    });
    const shared = {
      ...config,
      providers: [
        ...config.providers.map((p) => ({ ...p, name: `${p.name} pooled` })),
        { ...config.providers.at(-1)!, id: 'older' },
      ],
    };
    const shown = async (status: Thread['status'], wait = 0, changes: Partial<Thread> = {}) => {
      const open = { ...thread, model: 'hosted/pooled', privacyLocked: false, status, ...changes };
      await act(async () => root.render(<RoutePrivacyIndicator thread={open} config={shared} />));
      await act(async () => vi.advanceTimersByTimeAsync(wait));
      return container.querySelector('.route-privacy-pill')?.textContent;
    };
    const hosted = { provider: 'hosted' };
    expect(await shown('idle')).toBe('Free');
    expect(asked).toEqual([{}, hosted]);
    // A turn starts, waits on the user, goes on, and uses up what the plan includes.
    expect(await shown('running')).toBe('Free');
    await shown('waiting');
    await shown('running');
    recorded = false;
    expect(await shown('idle')).toBeUndefined();
    expect(asked).toEqual([{}, hosted, hosted, hosted]);
    // The plan's period begins again with the thread open and idle.
    recorded = true;
    expect(await shown('idle', 15 * 60_000)).toBe('Free');
    expect(asked).toEqual([{}, hosted, hosted, hosted, hosted]);
    // Nobody is asked for a thread kept private, or of a service that does not say.
    for (const changes of [{ privacyLocked: true }, { model: 'older/pooled' }]) {
      await shown('running', 0, changes);
      await shown('idle', 60 * 60_000, changes);
    }
    expect(asked).toHaveLength(5);
    // A whole listing that another provider held up does not bring back an older answer.
    let answer = () => {};
    slow = new Promise((resolve) => (answer = resolve));
    act(() => root.render(null));
    expect(await shown('idle')).toBe('Free');
    expect(asked.slice(5)).toEqual(expect.arrayContaining([{}, hosted]));
    answer();
    expect(await shown('idle')).toBe('Free');
  });

  it('clamps the open host menu horizontally inside the composer and viewport', () => {
    act(() =>
      root.render(
        <section className="composer">
          <div className="composer-controls">
            <HostSegment thread={thread} config={config} />
          </div>
        </section>,
      ),
    );
    const composer = container.querySelector<HTMLElement>('.composer')!;
    const anchor = container.querySelector<HTMLElement>('.host-menu-anchor')!;
    const hostButton = container.querySelector<HTMLButtonElement>('button[aria-label="Host"]')!;
    const originalWidth = window.innerWidth;
    Object.defineProperty(window, 'innerWidth', { value: 760, configurable: true });
    vi.spyOn(composer, 'getBoundingClientRect').mockReturnValue(new DOMRect(300, 600, 419, 100));
    vi.spyOn(anchor, 'getBoundingClientRect').mockReturnValue(new DOMRect(604, 610, 90, 22));
    const protoRect = HTMLElement.prototype.getBoundingClientRect;
    const menuSpy = vi
      .spyOn(HTMLElement.prototype, 'getBoundingClientRect')
      .mockImplementation(function (this: HTMLElement) {
        if (this.classList.contains('host-menu')) return new DOMRect(604, 480, 220, 120);
        if (this === composer) return new DOMRect(300, 600, 419, 100);
        if (this === anchor) return new DOMRect(604, 610, 90, 22);
        return protoRect.call(this);
      });
    try {
      act(() => hostButton.click());
      const menu = container.querySelector<HTMLElement>('.host-menu')!;
      // Composer right edge is 719 -> inner right 709; 220px menu clamps to left 489 (-115px from anchor 604).
      expect(menu.style.left).toBe('-115px');
    } finally {
      menuSpy.mockRestore();
      Object.defineProperty(window, 'innerWidth', { value: originalWidth, configurable: true });
    }
  });

  it('draws the remote server glyph for a linked host thread and the local laptop glyph for this machine', () => {
    act(() => root.render(<HostSegment thread={thread} config={config} />));
    const localGlyph = container.querySelector<SVGSVGElement>('.host-button-glyph')!;
    expect(localGlyph.querySelectorAll('rect')).toHaveLength(1);

    act(() => root.render(<HostSegment thread={{ ...thread, host: 'vm' }} config={config} />));
    const remoteGlyph = container.querySelector<SVGSVGElement>('.host-button-glyph')!;
    expect(remoteGlyph.querySelectorAll('rect')).toHaveLength(2);
  });
});
