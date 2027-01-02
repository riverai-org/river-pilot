// @vitest-environment jsdom
import { act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  defaultConfig,
  type Config,
  type NeedsYouNotice,
  type ProviderConfig,
  type ProviderLimits,
  type ProviderPreset,
  type ModelOffer,
  type ProviderWallet,
  type ProviderWalletsList,
  type SharingOffer,
  type Thread,
} from '../src/types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
}

const listeners = new Map<string, Set<(event: { payload: unknown }) => void>>();

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((event: string, cb: (payload: { payload: unknown }) => void) => {
    let set = listeners.get(event);
    if (!set) {
      set = new Set();
      listeners.set(event, set);
    }
    set.add(cb);
    return Promise.resolve(() => {
      set?.delete(cb);
    });
  }),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn(async () => {}),
}));

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));

import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { act as runAct, backend } from '../src/api';
import { NoticeCards } from '../src/NoticeCards';
import { ProviderSettings } from '../src/ProviderSettings';
import { Settings } from '../src/Settings';
import { rowsStore } from '../src/rows';
import { Transcript } from '../src/ThreadChat';
import type { Updates } from '../src/UpdateControls';
import {
  formatCardSummary,
  formatMicroUsd,
  getPendingSavedCardCharge,
  isDefinitePreChargeError,
  isSafeHttpsUrl,
  nonTopUpReason,
  refreshProviderWallets,
  resetProviderWalletsForTest,
  simulateReloadPendingChargesForTest,
  topupPresetsUsd,
  useProviderWallets,
  walletTone,
} from '../src/providerWallets';
import { resetProviderLimitsForTest } from '../src/providerLimits';
import {
  ContinueWithWalletCta,
  InlineRecovery,
  isQuotaExhaustedErrorText,
  ProviderWalletCard,
  ProviderWalletInline,
  QuickTopUpPanel,
  routePrivacyFor,
} from '../src/ProviderWallet';
import { StatusLimitsWidget } from '../src/UsageLimits';

const PERSONAL_WALLET: ProviderWallet = {
  account: 'hosted-api',
  name: 'Hosted API',
  signIn: 2,
  walletId: '11111111-2222-3333-4444-555555555555',
  walletLabel: 'Personal',
  isTeam: false,
  balanceMicroUsd: 25_000_000,
  creditLimitMicroUsd: 0,
  heldMicroUsd: 500_000,
  availableMicroUsd: 24_500_000,
  lowBalance: false,
  canTopUp: true,
  billingRail: 'stripe',
  hasSavedCard: true,
  cardSummary: {
    brand: 'visa',
    last4: '4242',
    expMonth: 12,
    expYear: 2030,
  },
  minTopupUsd: 10,
  billingUrl: 'https://billing.example.com/billing',
};

const HOSTED_LIMITS: ProviderLimits = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 1,
  windows: [
    {
      id: 'five_hour',
      label: '5-hour',
      usedPercent: 28,
      remainingPercent: 72,
      resetsAt: '2026-12-03T21:42:00Z',
      windowSeconds: 18_000,
    },
  ],
  checkedAt: '2026-12-03T18:30:00Z',
};

const HOSTED_SOURCE_PRESET: ProviderPreset = {
  id: 'hosted',
  name: 'Hosted',
  description: 'Free Hosted',
  connect: 'sign-in',
  signIn: 'hosted',
  oauth: {
    name: 'Hosted',
    issuer: 'https://hosted.example.com/oauth',
    clientId: 'river-pilot',
  },
  sharing: { url: 'https://hosted.example.com/v1/account/sharing' },
  limits: { url: 'https://hosted.example.com/v1/account/limits' },
  default: false,
  order: 5,
  providers: [
    {
      id: 'hosted',
      name: 'Hosted',
      preset: 'hosted',
      api: 'responses',
      baseUrl: 'https://hosted.example.com/v1',
      credential: 'session:hosted',
    },
  ],
};

const HOSTED_API_PRESET: ProviderPreset = {
  id: 'hosted-api',
  name: 'Hosted API',
  description: 'Pay-as-you-go Hosted API',
  connect: 'sign-in',
  signIn: 'hosted-api',
  oauth: {
    name: 'Hosted API',
    issuer: 'https://billing.example.com/oauth/river-pilot',
    clientId: 'river-pilot',
  },
  wallet: {
    url: 'https://billing.example.com/api/oauth/river-pilot/wallet',
    checkoutUrl: 'https://billing.example.com/api/oauth/river-pilot/topup/checkout',
    savedCardUrl: 'https://billing.example.com/api/oauth/river-pilot/topup/saved-card',
  },
  default: false,
  order: 6,
  providers: [
    {
      id: 'hosted-api',
      name: 'Hosted API',
      preset: 'hosted-api',
      api: 'responses',
      baseUrl: 'https://api.example.com/v1',
      credential: 'session:hosted-api',
    },
  ],
};

let roots: { root: Root; host: HTMLElement }[] = [];

async function settle() {
  for (let i = 0; i < 6; i++) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function mount(element: ReactElement): Promise<HTMLElement> {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const root = createRoot(host);
  roots.push({ root, host });
  await act(async () => {
    root.render(element);
  });
  await settle();
  return host;
}

function findButton(container: ParentNode, text: string): HTMLButtonElement | undefined {
  return [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (btn) => btn.textContent?.trim() === text,
  );
}

describe('providerWallets pure helpers', () => {
  it('formats micro-USD balances, tones, card summaries, presets, and safe URLs', () => {
    expect(formatMicroUsd(24_500_000)).toBe('$24.50');
    expect(formatMicroUsd(0)).toBe('$0.00');
    expect(formatMicroUsd(5_000)).toBe('<$0.01');
    expect(formatMicroUsd(1_234_560_000)).toBe('$1,234.56');
    expect(formatMicroUsd(-5_000_000)).toBe('-$5.00');

    expect(walletTone({ availableMicroUsd: 24_500_000, lowBalance: false })).toBe('ok');
    expect(walletTone({ availableMicroUsd: 2_000_000, lowBalance: true })).toBe('warn');
    expect(walletTone({ availableMicroUsd: 0, lowBalance: true })).toBe('exhausted');

    expect(topupPresetsUsd(10)).toEqual([10, 25, 50, 100]);
    expect(topupPresetsUsd(25)).toEqual([25, 50, 100]);
    expect(topupPresetsUsd(150)).toEqual([150, 300, 750]);

    expect(formatCardSummary({ brand: 'visa', last4: '4242', expMonth: 3, expYear: 2030 })).toBe(
      'Visa ···· 4242 · exp 03/2030',
    );
    expect(formatCardSummary({ brand: null, last4: '4242', expMonth: null, expYear: null })).toBe(
      'Card ···· 4242',
    );
    expect(formatCardSummary({ brand: 'amex', last4: null, expMonth: null, expYear: null })).toBe(
      'Amex',
    );
    expect(formatCardSummary({})).toBe('Saved card');

    expect(nonTopUpReason({ billingRail: 'aws_marketplace', isTeam: true })).toContain(
      'AWS Marketplace',
    );
    expect(nonTopUpReason({ billingRail: 'postpaid', isTeam: true })).toContain('postpaid');
    expect(nonTopUpReason({ billingRail: 'stripe', isTeam: true })).toBe(
      'Ask a team admin to add credits.',
    );

    expect(isSafeHttpsUrl('https://billing.example.com/billing')).toBe(true);
    expect(isSafeHttpsUrl('http://billing.example.com/billing')).toBe(false);
    expect(isSafeHttpsUrl('javascript:alert(1)')).toBe(false);
    expect(isSafeHttpsUrl('https://user:pass@billing.example.com/billing')).toBe(false);

    expect(
      isQuotaExhaustedErrorText(
        'Limit reached.\n\nresponses: HTTP 429: {"error":{"code":"quota_exhausted","message":"5h limit"}}',
      ),
    ).toBe(true);
    expect(
      isQuotaExhaustedErrorText(
        'Busy.\n\nresponses: HTTP 503: {"error":{"code":"capacity_exhausted","message":"busy"}}',
      ),
    ).toBe(false);

    expect(isDefinitePreChargeError(new Error('HTTP 400: invalid amount'))).toBe(true);
    expect(isDefinitePreChargeError(new Error('HTTP 402: card declined'))).toBe(true);
    expect(isDefinitePreChargeError(new Error('HTTP 422: unprocessable'))).toBe(true);
    expect(isDefinitePreChargeError(new Error('HTTP 408: request timeout'))).toBe(false);
    expect(isDefinitePreChargeError(new Error('HTTP 409: conflict'))).toBe(false);
    expect(isDefinitePreChargeError(new Error('HTTP 502: bad gateway'))).toBe(false);
    expect(isDefinitePreChargeError(new Error('network timeout'))).toBe(false);
  });

  it('distinguishes Free · Data sharing on vs Hosted API · private without affecting staff or BYOK', () => {
    const config: Config = {
      ...defaultConfig,
      providers: [
        {
          id: 'hosted',
          name: 'Hosted',
          preset: 'hosted',
          api: 'responses',
          baseUrl: 'https://hosted.example.com/v1',
          credential: 'session:hosted',
        },
        {
          id: 'hosted-api',
          name: 'Hosted API',
          preset: 'hosted-api',
          api: 'responses',
          baseUrl: 'https://api.example.com/v1',
          credential: 'session:hosted-api',
        },
        {
          id: 'openai',
          name: 'OpenAI',
          preset: 'openai',
          api: 'responses',
          baseUrl: 'https://api.openai.com/v1',
          credential: 'env:OPENAI_API_KEY',
        },
      ],
    };
    const sharedOn: SharingOffer[] = [
      {
        account: 'hosted',
        name: 'Hosted',
        signIn: 1,
        offered: true,
        enabled: true,
        version: 1,
        revision: 1,
        title: 'Share traces',
        disclosure: 'Shared',
        asked: true,
        promotion: {
          title: 'Free Kimi 3.1 Pro',
          label: 'Launch offer',
          text: 'Use it for free while you share.',
          models: ['kimi-3.1-pro'],
        },
      },
    ];
    const sharedOff: SharingOffer[] = [{ ...sharedOn[0], enabled: false }];

    expect(routePrivacyFor({ model: 'hosted/kimi-3.1-pro' }, config, sharedOn)?.label).toBe(
      'Free · Data sharing on',
    );
    // Sharing is the account's, free is the model's: one that is paid for is never called free.
    const terms = (offer: Partial<ModelOffer>): ModelOffer => ({
      requiresTraceSharing: false,
      billingMode: 'included_with_payg',
      isFree: false,
      isPromo: false,
      ...offer,
    });
    const shown = (model: string, offer?: ModelOffer) =>
      routePrivacyFor(
        { model: `hosted/${model}` },
        config,
        sharedOn,
        undefined,
        undefined,
        offer && [{ id: `hosted/${model}`, model, provider: 'hosted', api: 'responses', offer }],
      );
    // Paid use is not shared, unless the model is offered only for sharing.
    const paid = terms({ badge: 'Pay as you go', billingMode: 'payg' });
    expect(shown('claude-opus-5-5', paid)).toBeNull();
    expect(shown('claude-opus-5-5', { ...paid, requiresTraceSharing: true })).toMatchObject({
      kind: 'shared',
      label: 'Data sharing on',
    });
    // Nor does it lose the word that it is shared while its terms are unknown, or not free.
    for (const other of [undefined, terms({}), { ...paid, promoEndsAtMs: 1 }]) {
      const info = shown('claude-opus-5-5', other);
      expect(info).toMatchObject({ kind: 'shared', label: 'Data sharing on' });
      expect(info?.free).toBeFalsy();
    }
    // Free by the offer, by its service's own badge, or both; its own paid terms win over the offer.
    expect(shown('kimi-3.1-pro', terms({ badge: 'Free' }))?.free).toBe(true);
    expect(shown('claude-opus-5-6', terms({ badge: 'Free' }))?.free).toBe(true);
    expect(shown('kimi-3.1-pro', terms({ billingMode: 'payg' }))).toBeNull();
    // Where the service says whether the next turn is recorded, its word decides: a grant on a
    // paid rule is, and a free model whose included use has run out is not.
    expect(shown('claude-opus-5-5', { ...paid, recorded: true })).toMatchObject({
      kind: 'shared',
      label: 'Data sharing on',
    });
    expect(shown('claude-opus-5-5', { ...paid, recorded: false })).toBeNull();
    const free = terms({ badge: 'Free', requiresTraceSharing: true });
    expect(shown('kimi-3.1-pro', { ...free, recorded: true })?.free).toBe(true);
    expect(shown('kimi-3.1-pro', { ...free, recorded: false })).toBeNull();
    expect(shown('claude-opus-5-5', terms({ recorded: false }))).toBeNull();
    // Its word goes with the rest of a promotion that has ended.
    expect(shown('claude-opus-5-5', terms({ recorded: false, promoEndsAtMs: 1 }))?.label).toBe(
      'Data sharing on',
    );
    // Staff / non-sharing hosted account sees NO trace-shared label.
    expect(routePrivacyFor({ model: 'hosted/kimi-3.1-pro' }, config, sharedOff)).toBeNull();
    expect(routePrivacyFor({ model: 'hosted/kimi-3.1-pro' }, config, [])).toBeNull();
    // Nor does a plan that offers no sharing, whose offer is here only for what the service says.
    const noneOffered: SharingOffer[] = [
      {
        ...sharedOff[0],
        offered: false,
        title: '',
        disclosure: '',
        notice: 'Example doesn’t record your conversations on this plan.',
      },
    ];
    expect(routePrivacyFor({ model: 'hosted/kimi-3.1-pro' }, config, noneOffered)).toBeNull();
    // A thread kept private stays marked private on it.
    expect(
      routePrivacyFor({ model: 'hosted/kimi-3.1-pro', privacyLocked: true }, config, noneOffered),
    ).toMatchObject({ kind: 'private', label: 'Hosted · private', locked: true });
    // BYOK sees NO privacy label.
    expect(routePrivacyFor({ model: 'openai/gpt-5.5' }, config, sharedOn)).toBeNull();
    // Wallet provider (via wallet snapshot or preset capability) & privacy-locked threads show private label.
    expect(
      routePrivacyFor(
        { model: 'hosted-api/kimi-3.1-pro' },
        config,
        sharedOn,
        [PERSONAL_WALLET],
        [HOSTED_SOURCE_PRESET, HOSTED_API_PRESET],
      ),
    ).toMatchObject({
      kind: 'private',
      label: 'Hosted API · private',
      locked: false,
    });
    expect(
      routePrivacyFor({ model: 'hosted-api/kimi-3.1-pro', privacyLocked: true }, config, sharedOn, [
        PERSONAL_WALLET,
      ]),
    ).toMatchObject({
      kind: 'private',
      label: 'Hosted API · private',
      locked: true,
    });
  });
});

describe('ProviderWalletCard, StatusLimitsWidget, and overflow CTA', () => {
  beforeEach(() => {
    listeners.clear();
    vi.mocked(backend).mockReset();
    vi.mocked(invoke).mockReset();
    vi.mocked(openUrl).mockReset();
    vi.mocked(runAct).mockReset();
    vi.mocked(openUrl).mockResolvedValue(undefined);
    vi.mocked(runAct).mockResolvedValue({});
    resetProviderWalletsForTest();
    resetProviderLimitsForTest();
  });

  afterEach(async () => {
    for (const { root, host } of roots) {
      await act(async () => {
        root.unmount();
      });
      host.remove();
    }
    roots = [];
    resetProviderWalletsForTest();
    resetProviderLimitsForTest();
  });

  it('forgets the prior wallet and rejects its late read across route changes and resync', async () => {
    const snapshot = { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
    const reads = vi.mocked(backend);
    reads.mockResolvedValue(snapshot);
    function Watch() {
      const wallets = useProviderWallets();
      return <span>{wallets?.[0]?.walletLabel}</span>;
    }
    const host = await mount(<Watch />);
    expect(host.textContent).toBe('Personal');
    let finish!: (result: ProviderWalletsList) => void;
    reads.mockReturnValueOnce(
      new Promise<ProviderWalletsList>((done) => {
        finish = done;
      }),
    );
    const stale = refreshProviderWallets();
    await act(async () => roots[0].root.render(null));
    await act(async () => roots[0].root.render(<Watch />));
    expect(host.textContent).toBe('');
    reads.mockResolvedValue({
      accounts: ['hosted-api'],
      wallets: [{ ...PERSONAL_WALLET, signIn: 2, walletLabel: 'New' }],
    });
    await act(async () => {
      finish(snapshot);
      await stale;
    });
    expect(host.textContent).toBe('New');
    // Nor does it come back when it cannot be read after a resync.
    reads.mockResolvedValue({
      accounts: ['hosted-api'],
      wallets: [],
      transient: { 'hosted-api': 2 },
    });
    await act(async () => {
      for (const cb of listeners.get('river-pilot-resync') ?? []) cb({ payload: null });
    });
    expect(host.textContent).toBe('');
    reads.mockResolvedValue({ accounts: [], wallets: [] });
    await act(async () => {
      for (const cb of listeners.get('river-pilot-resync') ?? []) cb({ payload: null });
    });
    expect(host.textContent).toBe('');
  });

  it('renders wallet card with saved-card 1-click charge, 3DS redirect + poll, and auto-overflow toggle', async () => {
    let pollCalls = 0;
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'top_up_provider_wallet_saved_card') {
        expect((params as { amountCents: number }).amountCents).toBe(2500);
        return {
          paymentId: 'pay_3ds_1',
          status: 'requires_action',
          amountUsd: 25,
          redirectUrl: 'https://hooks.stripe.com/3ds/verify',
          message: 'Complete 3DS check.',
        };
      }
      if (method === 'poll_provider_wallet_saved_card') {
        pollCalls += 1;
        return {
          paymentId: 'pay_3ds_1',
          status: 'succeeded',
          amountUsd: 25,
          redirectUrl: null,
          message: null,
        };
      }
      if (method === 'refresh_provider_wallets' || method === 'provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [{ ...PERSONAL_WALLET, availableMicroUsd: 49_500_000 }],
        } satisfies ProviderWalletsList;
      }
      return undefined;
    });

    const onAutoOverflow = vi.fn();
    const host = await mount(
      <ProviderWalletCard
        wallet={PERSONAL_WALLET}
        autoOverflow={false}
        onAutoOverflowChange={onAutoOverflow}
        savedCardPollMs={10}
      />,
    );

    expect(host.textContent).toContain('Personal');
    expect(host.textContent).toContain('$24.50');
    expect(host.textContent).toContain('Auto-overflow when limit reached');

    // Toggle auto-overflow checkbox.
    const checkbox = host.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(checkbox.checked).toBe(false);
    await act(async () => {
      checkbox.click();
    });
    expect(onAutoOverflow).toHaveBeenCalledWith(true);

    // Open Add credits flow -> shows saved card summary and 1-click button.
    const addBtn = findButton(host, 'Add credits')!;
    await act(async () => {
      addBtn.click();
    });
    expect(host.textContent).toContain('Visa ···· 4242 · exp 12/2030');

    const chargeBtn = findButton(host, 'Add $25')!;
    await act(async () => {
      chargeBtn.click();
    });
    await settle();
    expect(openUrl).toHaveBeenCalledWith('https://hooks.stripe.com/3ds/verify');

    // Wait for fast 10ms poll to settle to succeeded.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 40));
    });
    await settle();
    expect(pollCalls).toBeGreaterThanOrEqual(1);
    expect(vi.mocked(backend)).toHaveBeenCalledWith('refresh_provider_wallets', {});
  });

  it('opens Stripe Checkout in browser and detects completion via balanceMicroUsd (ignoring hold releases)', async ({
    onTestFinished,
  }) => {
    // Keep the second response from racing the assertion on the first under load.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    onTestFinished(() => {
      vi.useRealTimers();
    });
    const heldWallet: ProviderWallet = {
      ...PERSONAL_WALLET,
      hasSavedCard: false,
      cardSummary: null,
      balanceMicroUsd: 10_000_000,
      heldMicroUsd: 10_000_000,
      availableMicroUsd: 0,
      lowBalance: true,
    };
    let refreshes = 0;
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'create_provider_wallet_checkout') {
        return {
          checkoutUrl: 'https://checkout.stripe.com/c/pay/cs_live_1',
          sessionId: 'cs_live_1',
        };
      }
      if (method === 'refresh_provider_wallets' || method === 'provider_wallets') {
        refreshes += 1;
        if (refreshes === 1) {
          // Hold releases (`availableMicroUsd` increases) without a real top-up (`balanceMicroUsd` unchanged).
          return {
            accounts: ['hosted-api'],
            wallets: [
              {
                ...heldWallet,
                heldMicroUsd: 0,
                availableMicroUsd: 10_000_000,
                balanceMicroUsd: 10_000_000,
              },
            ],
          } satisfies ProviderWalletsList;
        }
        // Real top-up lands: `balanceMicroUsd` increases to $35.00.
        return {
          accounts: ['hosted-api'],
          wallets: [
            {
              ...heldWallet,
              heldMicroUsd: 0,
              availableMicroUsd: 35_000_000,
              balanceMicroUsd: 35_000_000,
              lowBalance: false,
            },
          ],
        } satisfies ProviderWalletsList;
      }
      return undefined;
    });

    const host = await mount(<ProviderWalletCard wallet={heldWallet} checkoutPollMs={15} />);
    expect(host.textContent).toContain('$0.00');
    await act(async () => {
      findButton(host, 'Add credits')!.click();
    });
    await act(async () => {
      findButton(host, 'Continue to Stripe Checkout ($25)')!.click();
    });
    await settle();
    expect(openUrl).toHaveBeenCalledWith('https://checkout.stripe.com/c/pay/cs_live_1');

    // After first poll (hold release only), top-up panel remains open (not completed yet).
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15);
    });
    await settle();
    expect(refreshes).toBe(1);
    expect(host.querySelector('.wallet-topup-panel')).not.toBeNull();

    // After second poll (`balanceMicroUsd` increases), polling completes cleanly and closes panel.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15);
    });
    await settle();
    expect(refreshes).toBe(2);
    expect(host.querySelector('.wallet-topup-panel')).toBeNull();
  });

  it('degrades malformed card_summary to null and tolerates unknown future billingRail', async () => {
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [
            {
              ...PERSONAL_WALLET,
              billingRail: 'gcp_marketplace',
              cardSummary: {
                brand: 'visa',
                last4: '4242424242424242',
                expMonth: 12,
                expYear: 2030,
              },
            },
          ],
        };
      }
      return undefined;
    });
    await refreshProviderWallets(true);
    const host = await mount(
      <StatusLimitsWidget activeAccount="hosted-api" openEndpoints={vi.fn()} />,
    );
    expect(host.querySelector('.usage-limits-chip')?.textContent).toContain('$24.50');
  });

  it('shows non-admin team message and Open Billing link when canTopUp is false', async () => {
    const teamMemberWallet: ProviderWallet = {
      ...PERSONAL_WALLET,
      walletLabel: 'Acme Robotics',
      isTeam: true,
      canTopUp: false,
      hasSavedCard: false,
      cardSummary: null,
    };
    const host = await mount(<ProviderWalletCard wallet={teamMemberWallet} />);
    expect(host.textContent).toContain('Acme Robotics');
    expect(host.textContent).toContain('Team');
    expect(host.textContent).toContain('Ask a team admin to add credits.');
    expect(findButton(host, 'Add credits')).toBeUndefined();

    const billingBtn = findButton(host, 'Open Billing')!;
    await act(async () => {
      billingBtn.click();
    });
    expect(openUrl).toHaveBeenCalledWith('https://billing.example.com/billing');

    const inlineHost = await mount(<ProviderWalletInline wallet={teamMemberWallet} />);
    expect(inlineHost.textContent).toContain('Acme Robotics · $24.50');
  });

  it('shows wallet dollar balance in StatusBar when active and preserves % windows for metered accounts', async () => {
    vi.mocked(backend).mockResolvedValue(undefined);
    const openEndpoints = vi.fn();

    // Active on Hosted API -> shows dollar balance, NOT percentages.
    const apiHost = await mount(
      <StatusLimitsWidget
        activeAccount="hosted-api"
        openEndpoints={openEndpoints}
        limitsOverride={[HOSTED_LIMITS]}
        walletsOverride={[PERSONAL_WALLET]}
        defaultOpen
        nowOverride={Date.parse('2026-12-03T18:30:00Z')}
      />,
    );
    const apiChip = apiHost.querySelector<HTMLButtonElement>('.usage-limits-chip')!;
    expect(apiChip.dataset.mode).toBe('wallet');
    expect(apiChip.textContent).toContain('$24.50');
    expect(apiChip.textContent).not.toContain('72%');
    const menu = document.querySelector('.usage-limits-menu')!;
    expect(menu.querySelector('[role="progressbar"]')).toBeNull();
    expect(menu.textContent).not.toContain('72%');
    expect(menu.textContent).toContain('$24.50');

    // Active on Hosted -> keeps % rolling window chip unchanged.
    const hostedHost = await mount(
      <StatusLimitsWidget
        activeAccount="hosted"
        openEndpoints={openEndpoints}
        limitsOverride={[HOSTED_LIMITS]}
        walletsOverride={[PERSONAL_WALLET]}
        nowOverride={Date.parse('2026-12-03T18:30:00Z')}
      />,
    );
    const hostedChip = hostedHost.querySelector<HTMLButtonElement>('.usage-limits-chip')!;
    expect(hostedChip.dataset.mode).toBe('limits');
    expect(hostedChip.textContent).toContain('72%');
    expect(hostedChip.textContent).not.toContain('$24.50');
  });

  it('opens the fixed usage dashboard instead of falling back to unrelated limits or funds', async () => {
    const host = await mount(
      <StatusLimitsWidget
        activeAccount="chatgpt"
        chatgptPlan="pro"
        openEndpoints={vi.fn()}
        limitsOverride={[HOSTED_LIMITS]}
        walletsOverride={[PERSONAL_WALLET]}
      />,
    );
    expect(host.textContent).toContain('ChatGPT Pro');
    expect(host.textContent).not.toMatch(/[%$]/);
    await act(async () => host.querySelector('button')!.click());
    const menu = document.querySelector('.usage-limits-menu')!;
    expect(menu.textContent).not.toMatch(/[%$]/);
    await act(async () => menu.querySelector('a')!.click());
    expect(openUrl).toHaveBeenCalledWith('https://chatgpt.com/settings/usage');
  });

  it('shows a reported reset only on the failed ChatGPT request, not a busy or unrelated route', async () => {
    const provider = {
      ...HOSTED_SOURCE_PRESET.providers[0],
      id: 'chatgpt',
      preset: 'chatgpt',
      credential: 'session:chatgpt',
    };
    const preset = { id: 'chatgpt', signIn: 'chatgpt', providers: [provider] };
    vi.mocked(backend).mockResolvedValue([preset, HOSTED_SOURCE_PRESET]);
    const recovery = (code: string, route: ProviderConfig = provider, text?: string) => (
      <InlineRecovery
        source={{
          threadId: 't',
          model: `${route.id}/example`,
          config: { providers: [route] },
          privacyLocked: false,
        }}
        text={
          text ??
          `responses: HTTP 429: ${JSON.stringify({ error: { type: code, resets_at: 1893456000 } })}`
        }
        openProviders={vi.fn()}
        fail={vi.fn()}
      />
    );
    const host = await mount(recovery('usage_limit_reached'));
    expect(host.textContent).toContain(new Date(1893456000000).toLocaleString());
    expect(host.querySelector('a')?.href).toBe('https://chatgpt.com/settings/usage');
    expect(host.textContent).not.toContain('%');
    const stream = await mount(
      recovery(
        'usage_limit_reached',
        provider,
        'stream error: {"error":{"code":"usage_limit_reached","reset_at":"invalid"}}',
      ),
    );
    expect(stream.querySelector('a')).not.toBeNull();
    expect(stream.textContent).not.toContain('Reported reset');
    expect((await mount(recovery('rate_limit_exceeded'))).textContent).toBe('');
    expect(
      (await mount(recovery('usage_limit_reached', HOSTED_SOURCE_PRESET.providers[0]))).textContent,
    ).toBe('');
  });

  it('handles ContinueWithWalletCta across sign-in, $0 top-up, and funded 1-click overflow', async () => {
    const configWithApi: Config = {
      ...defaultConfig,
      providers: [...HOSTED_API_PRESET.providers],
      signIns: { 'hosted-api': HOSTED_API_PRESET.oauth! },
    };
    const notice: NeedsYouNotice = {
      id: 'limit-1',
      title: 'Hosted limit reached',
      text: '5-hour usage limit reached.',
      openProviders: true,
      overflowTarget: {
        preset: 'hosted-api',
        model: 'kimi-3.1-pro',
        threadId: 't-1',
      },
    };

    // Case 0 (B3): Notice without `threadId` never renders a Continue CTA (strictly bound to failing thread).
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_sharing') return { accounts: [], offers: [] };
      return undefined;
    });
    const threadlessNotice: NeedsYouNotice = {
      ...notice,
      id: 'limit-threadless',
      overflowTarget: { preset: 'hosted-api', model: 'kimi-3.1-pro' },
    };
    const host0 = await mount(
      <NoticeCards
        notices={[threadlessNotice]}
        fail={vi.fn()}
        config={defaultConfig}
        openProviders={vi.fn()}
      />,
    );
    expect(findButton(host0, 'Continue with Hosted API')).toBeUndefined();

    // Case 1 (#6): Not signed in -> clicking calls atomic `ensure_wallet_preset` (never overwriting
    // `providers` with a stale snapshot via `set_config`) and triggers OAuth `sign_in_begin`.
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'sign_in_status') {
        return {
          signedIn: false,
          ready: false,
          requiresReauth: false,
          email: null,
          plan: null,
          pending: false,
          error: null,
        };
      }
      if (cmd === 'sign_in_begin') return null;
      return null;
    });
    const ensuredCalls: unknown[] = [];
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'provider_presets') return [HOSTED_SOURCE_PRESET, HOSTED_API_PRESET];
      if (method === 'ensure_wallet_preset') {
        ensuredCalls.push(params);
        return { account: 'hosted-api', providerId: 'hosted-api', added: true };
      }
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return { accounts: [], wallets: [] };
      }
      if (method === 'provider_sharing') return { accounts: [], offers: [] };
      return undefined;
    });
    const host1 = await mount(
      <NoticeCards
        notices={[notice]}
        fail={vi.fn()}
        config={defaultConfig}
        openProviders={vi.fn()}
      />,
    );
    expect(host1.textContent).not.toMatch(/pro plan|upgrade plan|subscription plan/i);
    const cta1 = findButton(host1, 'Continue with Hosted API')!;
    await act(async () => {
      cta1.click();
    });
    await settle();
    expect(ensuredCalls).toEqual([{ preset: 'hosted-api' }]);
    expect(runAct).not.toHaveBeenCalled();
    expect(invoke).toHaveBeenCalledWith('sign_in_begin', { account: 'hosted-api' });

    // Case 2: Signed in + $0 balance -> opens inline quick top-up panel.
    resetProviderWalletsForTest();
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'sign_in_status') {
        return {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'dev@example.com',
          plan: null,
          pending: false,
          error: null,
        };
      }
      return null;
    });
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [
            { ...PERSONAL_WALLET, availableMicroUsd: 0, balanceMicroUsd: 0, lowBalance: true },
          ],
        };
      }
      return undefined;
    });
    await refreshProviderWallets(true);
    const host2 = await mount(
      <ContinueWithWalletCta
        model="kimi-3.1-pro"
        threadId="t-1"
        targetPreset="hosted-api"
        config={configWithApi}
      />,
    );
    await act(async () => {
      findButton(host2, 'Continue with Hosted API')!.click();
    });
    await settle();
    expect(host2.querySelector('.wallet-topup-panel')).not.toBeNull();
    expect(host2.textContent).toContain('Add $25');

    // Case 3: Signed in + funded -> immediately switches thread privately & resumes!
    resetProviderWalletsForTest();
    const overflowCalls: unknown[] = [];
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
      if (method === 'overflow_thread_to_wallet') {
        overflowCalls.push(params);
        return {
          thread: { id: 't-1', model: 'hosted-api/kimi-3.1-pro', privacyLocked: true } as Thread,
          model: 'hosted-api/kimi-3.1-pro',
          resumed: true,
        };
      }
      return undefined;
    });
    await refreshProviderWallets(true);
    const host3 = await mount(
      <ContinueWithWalletCta
        model="kimi-3.1-pro"
        threadId="t-1"
        targetPreset="hosted-api"
        config={configWithApi}
      />,
    );
    await act(async () => {
      findButton(host3, 'Continue with Hosted API')!.click();
    });
    await settle();
    expect(overflowCalls).toEqual([
      { threadId: 't-1', model: 'kimi-3.1-pro', providerId: 'hosted-api' },
    ]);
    expect(host3.textContent).toContain('Continuing privately on Hosted API credits.');
  });

  it('renders wallet inline pill, card, and auto-overflow toggle inside ProviderSettings', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'vendor_sign_ins') return [];
      if (cmd === 'sign_in_status') {
        return {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'dev@example.com',
          plan: null,
          pending: false,
          error: null,
        };
      }
      return null;
    });
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_presets') return [HOSTED_API_PRESET];
      if (method === 'provider_limits') return { accounts: [], limits: [] };
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
      return undefined;
    });

    const saveAutoOverflow = vi.fn(async () => true);
    const providers = [...HOSTED_API_PRESET.providers];
    const host = await mount(
      <ProviderSettings
        providers={providers}
        saved={providers}
        stage={vi.fn()}
        save={vi.fn(async () => true)}
        signIns={{ 'hosted-api': HOSTED_API_PRESET.oauth! }}
        saveSignIn={vi.fn(async () => true)}
        autoOverflowToWallet={false}
        saveAutoOverflowToWallet={saveAutoOverflow}
        chatgpt={{
          status: null,
          phase: null,
          error: '',
          act: vi.fn(async () => true),
          perform: vi.fn(async () => undefined),
        }}
        catalog={{
          list: { models: [], errors: [] },
          refreshing: false,
          error: '',
          refetch: vi.fn(async () => {}),
        }}
        threads={[]}
        canCheck={false}
        saving={false}
        fail={vi.fn()}
      />,
    );

    // Collapsed row shows inline wallet badge (`Personal · $24.50`).
    expect(host.querySelector('.provider-wallet-inline')?.textContent).toContain(
      'Personal · $24.50',
    );

    // Expand the wallet provider row -> shows full wallet card and opt-in auto-overflow toggle.
    const summaryBtn = host.querySelector<HTMLButtonElement>('.provider-summary')!;
    await act(async () => {
      summaryBtn.click();
    });
    await settle();
    expect(host.querySelector('.provider-wallet-card')?.textContent).toContain('$24.50');
    const toggle = host.querySelector<HTMLInputElement>(
      '.wallet-overflow-setting input[type="checkbox"]',
    )!;
    expect(toggle.checked).toBe(false);
    await act(async () => {
      toggle.click();
    });
    expect(saveAutoOverflow).toHaveBeenCalledWith(true);
  });

  it('resumes after first wallet sign-in even when setup publishes a new config', async () => {
    let ready = false;
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === 'sign_in_status' ? { signedIn: ready, ready } : null,
    );
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_presets') return [HOSTED_SOURCE_PRESET, HOSTED_API_PRESET];
      if (method === 'ensure_wallet_preset') {
        return { account: 'hosted-api', providerId: 'hosted-api', added: true };
      }
      if (method === 'refresh_provider_wallets') {
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
    });
    const renderRecovery = (added: boolean) => (
      <InlineRecovery
        source={{
          threadId: 'failed-thread',
          model: 'hosted/example',
          privacyLocked: false,
          config: {
            providers: [
              { ...HOSTED_SOURCE_PRESET.providers[0] },
              ...(added ? HOSTED_API_PRESET.providers : []),
            ],
            signIns: added ? { 'hosted-api': HOSTED_API_PRESET.oauth! } : {},
          },
        }}
        text={'responses: HTTP 429: {"error":{"code":"quota_exhausted"}}'}
        openProviders={vi.fn()}
        fail={vi.fn()}
      />
    );
    const host = await mount(renderRecovery(false));
    await act(async () => findButton(host, 'Continue with Hosted API')!.click());
    expect(invoke).toHaveBeenCalledWith('sign_in_begin', { account: 'hosted-api' });
    await act(async () => roots.at(-1)!.root.render(renderRecovery(true)));
    ready = true;
    await act(async () => {
      for (const cb of listeners.get('river-pilot-sign-in') ?? []) cb({ payload: null });
    });
    await settle();
    expect(
      vi.mocked(backend).mock.calls.filter(([op]) => op === 'overflow_thread_to_wallet'),
    ).toEqual([
      [
        'overflow_thread_to_wallet',
        { threadId: 'failed-thread', model: 'example', providerId: 'hosted-api' },
      ],
    ]);
  });

  it('shows ContinueWithWalletCta on inline quota_exhausted turn error cards for sharing sources only', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'sign_in_status') {
        return {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'dev@example.com',
          plan: null,
          pending: false,
          error: null,
        };
      }
      return null;
    });
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_presets') return [HOSTED_SOURCE_PRESET, HOSTED_API_PRESET];
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
      return undefined;
    });
    await refreshProviderWallets(true);

    const quotaItem = {
      id: 'err-1',
      threadId: 't-1',
      kind: 'error' as const,
      text: '5-hour limit reached.\n\nresponses: HTTP 429: {"error":{"code":"quota_exhausted","message":"5-hour limit reached."}}',
      state: 'complete' as const,
      at: '2026-12-03T18:30:00Z',
    };
    const configWithApi: Config = {
      ...defaultConfig,
      providers: [...HOSTED_API_PRESET.providers],
      signIns: { 'hosted-api': HOSTED_API_PRESET.oauth! },
    };

    const hostedHost = await mount(
      <Transcript
        cwd="/tmp"
        items={[quotaItem]}
        threadId="t-1"
        status="failed"
        recovery={{
          privacyLocked: false,
          model: 'hosted/kimi-3.1-pro',
          threadId: 't-1',
          config: {
            ...configWithApi,
            providers: [...HOSTED_SOURCE_PRESET.providers, ...configWithApi.providers],
          },
        }}
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    );
    expect(findButton(hostedHost, 'Continue with Hosted API')).toBeDefined();

    // Non-sharing source preset (e.g. already on wallet preset) renders NO overflow CTA.
    const walletSourceHost = await mount(
      <Transcript
        cwd="/tmp"
        items={[quotaItem]}
        threadId="t-3"
        status="failed"
        recovery={{
          privacyLocked: false,
          model: 'hosted-api/kimi-3.1-pro',
          threadId: 't-3',
          config: configWithApi,
        }}
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    );
    expect(findButton(walletSourceHost, 'Continue with Hosted API')).toBeUndefined();

    // Non-overflow thread (no `recovery` prop): does NOT show wallet CTA.
    const byokHost = await mount(
      <Transcript
        cwd="/tmp"
        items={[quotaItem]}
        threadId="t-2"
        status="failed"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    );
    expect(findButton(byokHost, 'Continue with Hosted API')).toBeUndefined();
  });

  it('preserves saved-card requestId and amountCents across ambiguous failure and panel close/reopen', async () => {
    const sentRequests: Array<{ account: string; amountCents: number; requestId: string }> = [];
    let attempt = 0;
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'top_up_provider_wallet_saved_card') {
        attempt += 1;
        sentRequests.push(params as { account: string; amountCents: number; requestId: string });
        if (attempt === 1) {
          throw new Error('connection reset while reading response');
        }
        return {
          paymentId: 'pay_dedup_1',
          status: 'succeeded',
          amountUsd: 10.01,
          redirectUrl: null,
          message: null,
        };
      }
      if (method === 'refresh_provider_wallets' || method === 'provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [{ ...PERSONAL_WALLET, availableMicroUsd: 34_510_000 }],
        } satisfies ProviderWalletsList;
      }
      return undefined;
    });

    const onFunded1 = vi.fn();
    const host1 = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} onFunded={onFunded1} />);

    // Custom fractional input normalizes display label to exact cents sent (`10.006` -> 1001 cents -> `$10.01`).
    const input = host1.querySelector<HTMLInputElement>('input[type="number"]')!;
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    await act(async () => {
      setter.call(input, '10.006');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const chargeBtn = findButton(host1, 'Add $10.01')!;
    expect(chargeBtn).toBeDefined();

    // First attempt fails ambiguously -> preserves requestId and locks amount controls.
    await act(async () => {
      chargeBtn.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(1);
    expect(sentRequests[0].amountCents).toBe(1001);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: sentRequests[0].requestId,
      amountCents: 1001,
      status: 'ambiguous',
    });
    expect(findButton(host1, 'Retry charge ($10.01)')).toBeDefined();
    expect(findButton(host1, 'Add $10.01')).toBeUndefined();
    expect(findButton(host1, 'Use Stripe Checkout…')).toBeUndefined();
    expect(host1.querySelector<HTMLInputElement>('input[type="number"]')!.disabled).toBe(true);

    // Close and reopen `QuickTopUpPanel` (fresh React mount) -> recovery state persists.
    const mounted1 = roots.pop()!;
    await act(async () => {
      mounted1.root.unmount();
    });
    mounted1.host.remove();

    const onFunded2 = vi.fn();
    const host2 = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} onFunded={onFunded2} />);
    expect(host2.querySelector<HTMLInputElement>('input[type="number"]')!.disabled).toBe(true);
    const retryBtn = findButton(host2, 'Retry charge ($10.01)')!;
    expect(retryBtn).toBeDefined();

    // Retrying sends the EXACT same requestId and amountCents so Console deduplicates cleanly.
    await act(async () => {
      retryBtn.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(2);
    expect(sentRequests[1]).toEqual(sentRequests[0]);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
    expect(onFunded2).toHaveBeenCalledTimes(1);
  });

  it('retains paymentId on poll timeout across panel closure and prevents starting a second charge until resolved', async () => {
    let pollAttempt = 0;
    const polledIds: string[] = [];
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'top_up_provider_wallet_saved_card') {
        return {
          paymentId: 'pay_3ds_slow',
          status: 'requires_action',
          amountUsd: 25,
          redirectUrl: 'https://hooks.stripe.com/3ds/slow',
          message: 'Complete 3DS verification.',
        };
      }
      if (method === 'poll_provider_wallet_saved_card') {
        pollAttempt += 1;
        polledIds.push((params as { paymentId: string }).paymentId);
        if (pollAttempt === 1) {
          return {
            paymentId: 'pay_3ds_slow',
            status: 'requires_action',
            amountUsd: 25,
            redirectUrl: 'https://hooks.stripe.com/3ds/slow',
            message: 'Still waiting on 3DS.',
          };
        }
        return {
          paymentId: 'pay_3ds_slow',
          status: 'succeeded',
          amountUsd: 25,
          redirectUrl: null,
          message: null,
        };
      }
      if (method === 'refresh_provider_wallets' || method === 'provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [{ ...PERSONAL_WALLET, availableMicroUsd: 49_500_000 }],
        } satisfies ProviderWalletsList;
      }
      return undefined;
    });

    const host1 = await mount(
      <QuickTopUpPanel wallet={PERSONAL_WALLET} savedCardPollMs={15} savedCardPollMaxMs={5} />,
    );
    await act(async () => {
      findButton(host1, 'Add $25')!.click();
    });
    await settle();

    // Let first poll run past `savedCardPollMaxMs` so polling times out cleanly.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 35));
    });
    await settle();
    expect(polledIds).toEqual(['pay_3ds_slow']);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      paymentId: 'pay_3ds_slow',
      redirectUrl: 'https://hooks.stripe.com/3ds/slow',
      status: 'requires_action',
    });
    expect(findButton(host1, 'Check payment status')).toBeDefined();
    expect(findButton(host1, 'Open 3DS verification')).toBeDefined();
    expect(findButton(host1, 'Add $25')).toBeUndefined();
    expect(findButton(host1, 'Use Stripe Checkout…')).toBeUndefined();

    // Unmount and remount -> still locked to `pay_3ds_slow` until resolved.
    const mounted1 = roots.pop()!;
    await act(async () => {
      mounted1.root.unmount();
    });
    mounted1.host.remove();

    const onFunded = vi.fn();
    const host2 = await mount(
      <QuickTopUpPanel
        wallet={PERSONAL_WALLET}
        onFunded={onFunded}
        savedCardPollMs={15}
        savedCardPollMaxMs={1000}
      />,
    );
    expect(host2.querySelector<HTMLInputElement>('input[type="number"]')!.disabled).toBe(true);
    expect(findButton(host2, 'Add $25')).toBeUndefined();

    // User can reopen 3DS verification link directly.
    vi.mocked(openUrl).mockClear();
    await act(async () => {
      findButton(host2, 'Open 3DS verification')!.click();
    });
    expect(openUrl).toHaveBeenCalledWith('https://hooks.stripe.com/3ds/slow');

    // Checking payment status polls `pay_3ds_slow`, settles to succeeded, and clears pending state.
    await act(async () => {
      findButton(host2, 'Check payment status')!.click();
    });
    await settle();
    expect(polledIds).toEqual(['pay_3ds_slow', 'pay_3ds_slow']);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
    expect(onFunded).toHaveBeenCalledTimes(1);
  });

  it('clears pending saved-card state on definite 4xx rejection so user can retry or switch', async () => {
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'top_up_provider_wallet_saved_card') {
        throw new Error('Hosted API could not charge the saved card: HTTP 402: Card declined');
      }
      return undefined;
    });
    const host = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} />);
    await act(async () => {
      findButton(host, 'Add $25')!.click();
    });
    await settle();
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
    expect(findButton(host, 'Add $25')).toBeDefined();
    expect(findButton(host, 'Use Stripe Checkout…')).toBeDefined();
    expect(host.textContent).toContain('HTTP 402: Card declined');
  });

  it('hides autoOverflowToWallet toggle in Settings for sharedClient windows', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'vendor_sign_ins') return [];
      if (cmd === 'sign_in_status') {
        return {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'dev@example.com',
          plan: null,
          pending: false,
          error: null,
        };
      }
      return null;
    });
    vi.mocked(backend).mockImplementation(async (method: string) => {
      if (method === 'provider_presets') return [HOSTED_API_PRESET];
      if (method === 'provider_limits') return { accounts: [], limits: [] };
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
      if (method === 'list_sounds') return [];
      if (method === 'models') return { models: [], errors: [] };
      return undefined;
    });

    const updates: Updates = {
      status: {
        currentBuildId: 'dev',
        development: false,
        clientOnly: true,
        available: null,
        phase: 'idle',
        received: 0,
        total: null,
        error: null,
      },
      open: false,
      setOpen: vi.fn(),
      dismiss: vi.fn(),
      saving: false,
      phase: 'idle',
      progress: null,
      busy: false,
      changingChannel: false,
      checking: false,
      checked: false,
      error: '',
      check: vi.fn(),
      setChannel: vi.fn(),
      install: vi.fn(),
      failure: { shown: null, dismiss: vi.fn() },
      goingBack: null,
      goBack: vi.fn(),
      cancelGoBack: vi.fn(),
      restart: {
        sequence: null,
        failure: null,
        start: vi.fn(),
        cancel: vi.fn(),
        clearFailure: vi.fn(),
      },
    };
    const configWithApi: Config = {
      ...defaultConfig,
      providers: [...HOSTED_API_PRESET.providers],
      signIns: { 'hosted-api': HOSTED_API_PRESET.oauth! },
      autoOverflowToWallet: false,
    };

    const host = await mount(
      <Settings
        config={configWithApi}
        configPath="/tmp/config.toml"
        updates={updates}
        chatgpt={{
          status: null,
          phase: null,
          error: '',
          act: vi.fn(async () => true),
          perform: vi.fn(async () => undefined),
        }}
        section="endpoints"
        sharedClient
        close={vi.fn()}
        fail={vi.fn()}
      />,
    );

    const summaryBtn = host.querySelector<HTMLButtonElement>('.provider-summary')!;
    await act(async () => {
      summaryBtn.click();
    });
    await settle();
    expect(host.querySelector('.provider-wallet-card')?.textContent).toContain('$24.50');
    expect(host.querySelector('.wallet-overflow-setting')).toBeNull();
  });

  it('preserves pending saved-card requestId across reconnect rowsStore.invalidate() and clears on sign-in epoch change', async () => {
    const sentRequests: { requestId: string; amountCents: number }[] = [];
    let attempt = 0;
    let walletEpoch = PERSONAL_WALLET.signIn;
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: [{ ...PERSONAL_WALLET, signIn: walletEpoch }],
        };
      }
      if (method === 'top_up_provider_wallet_saved_card') {
        const p = params as { requestId: string; amountCents: number };
        sentRequests.push({ requestId: p.requestId, amountCents: p.amountCents });
        attempt += 1;
        if (attempt === 1) {
          throw new Error('connection reset while reading charge response');
        }
        return {
          paymentId: 'pay_after_reconnect',
          status: 'succeeded',
          amountUsd: p.amountCents / 100,
          redirectUrl: null,
          message: null,
        };
      }
      return undefined;
    });

    function ReconnectHarness() {
      useProviderWallets();
      return <QuickTopUpPanel wallet={PERSONAL_WALLET} />;
    }

    const host = await mount(<ReconnectHarness />);
    await act(async () => {
      findButton(host, 'Add $25')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(1);
    const originalRequestId = sentRequests[0].requestId;

    // Simulate reconnect recovery (`rowsStore.invalidate()` emits `everything: true`
    // straight into `shouldRefreshFromRows` on the live `useProviderWallets` watcher).
    await act(async () => {
      rowsStore.invalidate();
    });
    await settle();

    // Unresolved payment identity MUST survive reconnect for the same sign-in epoch.
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: originalRequestId,
      amountCents: 2500,
      status: 'ambiguous',
    });

    // Retry reuses the exact same requestId.
    await act(async () => {
      findButton(host, 'Retry charge ($25.00)')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(2);
    expect(sentRequests[1]).toEqual(sentRequests[0]);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();

    // Now simulate an ambiguous failure followed by refresh requiring
    // reauthentication (`ready: false`) and signing back into the SAME wallet
    // with a brand-new sign-in epoch: MUST preserve and reuse the original requestId!
    attempt = 0;
    await act(async () => {
      findButton(host, 'Add $25')!.click();
    });
    await settle();
    const reauthRequestId = sentRequests[2].requestId;
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: reauthRequestId,
      amountCents: 2500,
      walletId: PERSONAL_WALLET.walletId,
      status: 'ambiguous',
    });

    // OAuth emits `ready: false` when refresh requires reauthentication.
    await act(async () => {
      for (const cb of listeners.get('river-pilot-sign-in') ?? []) {
        cb({
          payload: {
            account: 'hosted-api',
            signIn: walletEpoch,
            ready: false,
          },
        });
      }
    });
    await settle();
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: reauthRequestId,
      amountCents: 2500,
      status: 'ambiguous',
    });

    // User signs back into the SAME wallet with a new sign-in epoch (`walletEpoch + 1`).
    walletEpoch = PERSONAL_WALLET.signIn + 1;
    await act(async () => {
      for (const cb of listeners.get('river-pilot-sign-in') ?? []) {
        cb({
          payload: {
            account: 'hosted-api',
            signIn: walletEpoch,
            ready: true,
          },
        });
      }
      await refreshProviderWallets(true);
    });
    await settle();

    // Another wallet on the same account is NOT blocked, while the original wallet
    // still holds its unresolved payment identity and reuses `reauthRequestId`!
    expect(
      getPendingSavedCardCharge('hosted-api', '99999999-9999-9999-9999-999999999999'),
    ).toBeUndefined();
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: reauthRequestId,
      amountCents: 2500,
      status: 'ambiguous',
    });
    await act(async () => {
      findButton(host, 'Retry charge ($25.00)')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(4);
    expect(sentRequests[3]).toEqual({ requestId: reauthRequestId, amountCents: 2500 });
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
  });

  it('preserves ambiguous requestId across wallet-discovery 404 and rejected 403/404 retries until terminal recovery', async () => {
    const sentRequests: { requestId: string; amountCents: number }[] = [];
    let attempt = 0;
    let walletAvailable = true;
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        return {
          accounts: ['hosted-api'],
          wallets: walletAvailable ? [PERSONAL_WALLET] : [],
        };
      }
      if (method === 'top_up_provider_wallet_saved_card') {
        const p = params as { requestId: string; amountCents: number };
        sentRequests.push({ requestId: p.requestId, amountCents: p.amountCents });
        attempt += 1;
        if (attempt === 1) {
          throw new Error('connection reset while reading charge response');
        }
        if (attempt === 2) {
          throw new Error('Hosted API could not charge the saved card: HTTP 404: OAuth disabled');
        }
        if (attempt === 3) {
          throw new Error(
            'Hosted API could not charge the saved card: HTTP 403: Temporarily forbidden',
          );
        }
        return {
          paymentId: 'pay_recovered',
          status: 'succeeded',
          amountUsd: p.amountCents / 100,
          redirectUrl: null,
          message: null,
        };
      }
      return undefined;
    });

    const host = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} />);
    await act(async () => {
      findButton(host, 'Add $25')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(1);
    const originalRequestId = sentRequests[0].requestId;

    // 1. Wallet discovery returns 404 (absent from `wallets` while still configured):
    //    MUST NOT clear the unresolved payment identity.
    walletAvailable = false;
    await act(async () => {
      await refreshProviderWallets(true);
    });
    await settle();
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: originalRequestId,
      amountCents: 2500,
      status: 'ambiguous',
    });

    // 2. Retry rejected with HTTP 404 (e.g. OAuth temporarily disabled) and then HTTP 403:
    //    MUST NOT clear the unresolved payment identity either.
    for (let i = 0; i < 2; i++) {
      await act(async () => {
        findButton(host, 'Retry charge ($25.00)')!.click();
      });
      await settle();
      expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
        requestId: originalRequestId,
        amountCents: 2500,
        status: 'ambiguous',
      });
    }

    // 3. Once service recovers, retrying STILL sends the exact same requestId and clears on success.
    walletAvailable = true;
    await act(async () => {
      findButton(host, 'Retry charge ($25.00)')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(4);
    expect(
      sentRequests.every((r) => r.requestId === originalRequestId && r.amountCents === 2500),
    ).toBe(true);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
  });

  it('persists unresolved saved-card requestId across full window reload, watcher startup, and same-epoch token refresh', async () => {
    const sentRequests: { requestId: string; amountCents: number }[] = [];
    let attempt = 0;
    let resolveInitialWalletRead: ((list: ProviderWalletsList) => void) | undefined;
    let holdInitialRead = false;
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'provider_wallets' || method === 'refresh_provider_wallets') {
        if (holdInitialRead) {
          holdInitialRead = false;
          return new Promise<ProviderWalletsList>((resolve) => {
            resolveInitialWalletRead = resolve;
          });
        }
        return { accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] };
      }
      if (method === 'top_up_provider_wallet_saved_card') {
        const p = params as { requestId: string; amountCents: number };
        sentRequests.push({ requestId: p.requestId, amountCents: p.amountCents });
        attempt += 1;
        if (attempt === 1) {
          throw new Error('socket closed while awaiting response');
        }
        return {
          paymentId: 'pay_after_window_reload',
          status: 'succeeded',
          amountUsd: p.amountCents / 100,
          redirectUrl: null,
          message: null,
        };
      }
      return undefined;
    });

    const host1 = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} />);
    await act(async () => {
      findButton(host1, 'Add $25')!.click();
    });
    await settle();
    expect(sentRequests).toHaveLength(1);
    const originalRequestId = sentRequests[0].requestId;

    // Tear down React + reset ALL in-memory wallet module state (`byAccount`,
    // `seenSignIn`, `configuredAccounts`, `pendingCharges`) and re-hydrate strictly
    // from localStorage (simulating Reload Window / full app restart).
    const mounted1 = roots.pop()!;
    await act(async () => {
      mounted1.root.unmount();
    });
    mounted1.host.remove();
    listeners.clear();
    simulateReloadPendingChargesForTest();

    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: originalRequestId,
      amountCents: 2500,
      walletId: PERSONAL_WALLET.walletId,
      status: 'ambiguous',
    });

    // Fresh window mount starts the wallet watcher while the initial wallet read
    // is still in flight, then delivers a same-epoch token-refresh sign-in event.
    function ReloadedWindow() {
      useProviderWallets();
      return <QuickTopUpPanel wallet={PERSONAL_WALLET} />;
    }
    holdInitialRead = true;
    const host2 = await mount(<ReloadedWindow />);
    await settle();

    // Deliver a same-epoch token refresh event BEFORE the initial wallet response lands.
    await act(async () => {
      for (const cb of listeners.get('river-pilot-sign-in') ?? []) {
        cb({
          payload: {
            account: 'hosted-api',
            signIn: PERSONAL_WALLET.signIn,
            ready: true,
          },
        });
      }
    });
    await settle();

    // Pending charge MUST still be intact in memory AND localStorage!
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toMatchObject({
      requestId: originalRequestId,
      amountCents: 2500,
      walletId: PERSONAL_WALLET.walletId,
      status: 'ambiguous',
    });
    expect(localStorage.getItem('provider-wallets.pending-saved-card-charges.v1')).toContain(
      originalRequestId,
    );

    // Finish the initial wallet read, then retry and verify exact requestId reuse.
    await act(async () => {
      resolveInitialWalletRead?.({ accounts: ['hosted-api'], wallets: [PERSONAL_WALLET] });
    });
    await settle();

    expect(findButton(host2, 'Add $25')).toBeUndefined();
    await act(async () => {
      findButton(host2, 'Retry charge ($25.00)')!.click();
    });
    await settle();

    expect(sentRequests).toHaveLength(2);
    expect(sentRequests[1]).toEqual(sentRequests[0]);
    expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
    expect(localStorage.getItem('provider-wallets.pending-saved-card-charges.v1')).toBeNull();
  });

  it('refuses to submit a saved-card charge when localStorage.setItem fails', async () => {
    const sentRequests: unknown[] = [];
    vi.mocked(backend).mockImplementation(async (method: string, params?: object) => {
      if (method === 'top_up_provider_wallet_saved_card') {
        sentRequests.push(params);
        return {
          paymentId: 'pay_should_not_run',
          status: 'succeeded',
          amountUsd: 25,
          redirectUrl: null,
          message: null,
        };
      }
      return undefined;
    });
    const setItemSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('QuotaExceededError', 'QuotaExceededError');
    });
    try {
      const host = await mount(<QuickTopUpPanel wallet={PERSONAL_WALLET} />);
      await act(async () => {
        findButton(host, 'Add $25')!.click();
      });
      await settle();

      expect(sentRequests).toHaveLength(0);
      expect(getPendingSavedCardCharge('hosted-api', PERSONAL_WALLET.walletId)).toBeUndefined();
      expect(host.textContent).toContain(
        'Could not save the payment request locally before charging',
      );
      // Stripe Checkout remains available as a safe fallback.
      expect(findButton(host, 'Use Stripe Checkout…')).toBeDefined();
    } finally {
      setItemSpy.mockRestore();
    }
  });
});
