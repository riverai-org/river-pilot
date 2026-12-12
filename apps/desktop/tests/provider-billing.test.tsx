// @vitest-environment jsdom
import { act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ProviderBillingList, ProviderBillingSnapshot } from '../src/types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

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

vi.mock('../src/api', () => ({
  backend: vi.fn(),
}));

vi.mock('../src/openLink', () => ({
  openWebUrl: vi.fn(() => Promise.resolve()),
  safeWebUrl: vi.fn((raw: string, opts?: { httpsOnly?: boolean }) => {
    try {
      const u = new URL(raw.trim());
      if (opts?.httpsOnly && u.protocol !== 'https:') return undefined;
      if (u.username || u.password) return undefined;
      return u.toString();
    } catch {
      return undefined;
    }
  }),
}));

import { backend } from '../src/api';
import { openWebUrl } from '../src/openLink';
import { ProviderBillingCard } from '../src/ProviderBillingCard';
import {
  canManageBillingPortal,
  eligibleUpgradePlans,
  formatPlanPrice,
  formatSubscriptionSubtitle,
  refreshProviderBilling,
  resetProviderBillingForTests,
  useAccountBilling,
} from '../src/providerBilling';

const backendMock = vi.mocked(backend);
const openWebUrlMock = vi.mocked(openWebUrl);

const FREE_SNAPSHOT: ProviderBillingSnapshot = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 1,
  checkoutEnabled: false,
  paygEligible: false,
  minTopupUsd: 10,
  plan: {
    planId: 'pilot_free',
    displayName: 'Starter Free',
    priceKind: 'free',
    includedCreditsMicroUsd: 0,
    allowPaygOverage: false,
    checkoutEnabled: false,
  },
  subscription: null,
  credits: { balanceMicroUsd: 0, overagePaused: false },
  availablePlans: [],
  canCheckoutSubscription: true,
  canCheckoutTopup: true,
  canOpenPortal: true,
};

const UPGRADEABLE_SNAPSHOT: ProviderBillingSnapshot = {
  ...FREE_SNAPSHOT,
  checkoutEnabled: true,
  paygEligible: true,
  credits: { balanceMicroUsd: 12_500_000, overagePaused: false },
  availablePlans: [
    {
      planId: 'pilot_pro',
      displayName: 'Pro Plan',
      priceKind: 'recurring',
      unitAmountCents: 2000,
      billingInterval: 'month',
      products: ['pilot'],
      includedCreditsMicroUsd: 0,
      allowPaygOverage: true,
      checkoutEnabled: true,
    },
  ],
};

let host: HTMLDivElement;
let root: Root;

function render(element: ReactElement) {
  act(() => {
    root.render(element);
  });
}

function emitEvent(name: string, payload: unknown) {
  for (const cb of [...(listeners.get(name) ?? [])]) {
    cb({ payload });
  }
}

describe('ProviderBilling', () => {
  beforeEach(() => {
    listeners.clear();
    backendMock.mockReset();
    openWebUrlMock.mockReset();
    openWebUrlMock.mockResolvedValue(undefined);
    resetProviderBillingForTests();
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    host.remove();
    resetProviderBillingForTests();
  });

  it('displays free plan cleanly with zero paid actions while checkoutEnabled is false', () => {
    render(<ProviderBillingCard billing={FREE_SNAPSHOT} />);
    expect(host.textContent).toContain('Plan & billing');
    expect(host.textContent).toContain('Starter Free');
    expect(host.textContent).toContain('Free');
    expect(host.textContent).not.toContain('Upgrade');
    expect(host.textContent).not.toContain('Add credits');
    expect(host.textContent).not.toContain('Manage billing');
    expect(host.textContent).not.toContain('Credits');
  });

  it('launches Upgrade checkout, integer-cent top-up, and portal with bound signIn', async () => {
    backendMock.mockImplementation((method: string) => {
      if (method === 'provider_billing_checkout_subscription') {
        return Promise.resolve({ url: 'https://checkout.example.com/sub/1' });
      }
      if (method === 'provider_billing_checkout_topup') {
        return Promise.resolve({ url: 'https://checkout.example.com/topup/25' });
      }
      if (method === 'provider_billing_portal') {
        return Promise.resolve({ url: 'https://billing.example.com/portal/1' });
      }
      return Promise.resolve({});
    });

    render(<ProviderBillingCard billing={UPGRADEABLE_SNAPSHOT} />);
    expect(host.textContent).toContain('$12.50');
    expect(host.textContent).toContain('Pro Plan');
    expect(host.textContent).toContain('$20/month');

    const upgradeBtn = [...host.querySelectorAll('button')].find(
      (b) => b.textContent === 'Upgrade',
    );
    expect(upgradeBtn).toBeTruthy();
    await act(async () => {
      upgradeBtn?.click();
    });
    expect(backendMock).toHaveBeenCalledWith('provider_billing_checkout_subscription', {
      account: 'hosted',
      signIn: 1,
      planId: 'pilot_pro',
    });
    expect(openWebUrlMock).toHaveBeenCalledWith('https://checkout.example.com/sub/1');

    const addCreditsBtn = [...host.querySelectorAll('button')].find(
      (b) => b.textContent === 'Add credits…',
    );
    await act(async () => {
      addCreditsBtn?.click();
    });
    const preset25 = [...host.querySelectorAll('button')].find((b) => b.textContent === '$25');
    await act(async () => {
      preset25?.click();
    });
    expect(backendMock).toHaveBeenCalledWith('provider_billing_checkout_topup', {
      account: 'hosted',
      signIn: 1,
      amountCents: 2500,
    });
    expect(openWebUrlMock).toHaveBeenCalledWith('https://checkout.example.com/topup/25');

    const portalBtn = [...host.querySelectorAll('button')].find(
      (b) => b.textContent === 'Manage billing…',
    );
    await act(async () => {
      portalBtn?.click();
    });
    expect(backendMock).toHaveBeenCalledWith('provider_billing_portal', {
      account: 'hosted',
      signIn: 1,
    });
    expect(openWebUrlMock).toHaveBeenCalledWith('https://billing.example.com/portal/1');
  });

  it('rejects unsafe redirect URLs without opening the browser', async () => {
    backendMock.mockResolvedValue({ url: 'http://checkout.example.com/insecure' });
    render(<ProviderBillingCard billing={UPGRADEABLE_SNAPSHOT} />);
    const portalBtn = [...host.querySelectorAll('button')].find(
      (b) => b.textContent === 'Manage billing…',
    );
    await act(async () => {
      portalBtn?.click();
    });
    expect(openWebUrlMock).not.toHaveBeenCalled();
    expect(host.textContent).toContain('unsafe or invalid billing URL');
  });

  it('labels admin_grant end dates as Ends, preserves PAYG portal, and gates Stripe upgrades', () => {
    const grantSub = {
      id: 'grant_1',
      planId: 'pilot_pro',
      rail: 'admin_grant',
      status: 'active',
      currentPeriodEndMs: Date.UTC(2027, 0, 15),
      cancelAtPeriodEnd: false,
    };
    expect(formatSubscriptionSubtitle(grantSub)).toContain('Ends ');
    expect(formatSubscriptionSubtitle(grantSub)).not.toContain('Renews');

    const grantSnap: ProviderBillingSnapshot = {
      ...UPGRADEABLE_SNAPSHOT,
      plan: UPGRADEABLE_SNAPSHOT.availablePlans![0],
      subscription: grantSub,
    };
    expect(canManageBillingPortal(grantSnap)).toBe(true);

    const stripeSnap: ProviderBillingSnapshot = {
      ...UPGRADEABLE_SNAPSHOT,
      plan: UPGRADEABLE_SNAPSHOT.availablePlans![0],
      subscription: { ...grantSub, rail: 'stripe' },
    };
    expect(eligibleUpgradePlans(stripeSnap)).toEqual([]);
    expect(
      formatPlanPrice({ ...UPGRADEABLE_SNAPSHOT.availablePlans![0], unitAmountCents: 1999 }),
    ).toBe('$19.99/month');
  });

  it('clears cached billing on sign-out, holds transient errors only for same epoch, and ignores unknown op on old daemons', async () => {
    function Harness() {
      const b = useAccountBilling('hosted');
      return <div data-testid="state">{b ? `${b.plan?.planId}:${b.signIn}` : 'none'}</div>;
    }

    const list: ProviderBillingList = { accounts: ['hosted'], billing: [FREE_SNAPSHOT] };
    backendMock.mockResolvedValueOnce(list);
    render(<Harness />);
    await act(async () => {
      await Promise.resolve();
    });
    expect(host.textContent).toBe('pilot_free:1');

    // Transient failure with matching epoch holds previous snapshot.
    backendMock.mockResolvedValueOnce({
      accounts: ['hosted'],
      billing: [],
      transient: { hosted: 1 },
    });
    await act(async () => {
      await refreshProviderBilling();
    });
    expect(host.textContent).toBe('pilot_free:1');

    // Sign-out event clears snapshot immediately.
    backendMock.mockResolvedValueOnce({ accounts: ['hosted'], billing: [] });
    await act(async () => {
      emitEvent('river-pilot-sign-in', { account: 'hosted', ready: false });
      await Promise.resolve();
    });
    expect(host.textContent).toBe('none');

    // Missed sign-in event during disconnect: `river-pilot-resync` immediately invalidates
    // Account A's cached billing and loads Account B's fresh snapshot (epoch 2).
    backendMock.mockResolvedValueOnce({ accounts: ['hosted'], billing: [FREE_SNAPSHOT] });
    await act(async () => {
      await refreshProviderBilling();
    });
    expect(host.textContent).toBe('pilot_free:1');

    let resolveResync!: (v: ProviderBillingList) => void;
    backendMock.mockImplementationOnce(
      () => new Promise<ProviderBillingList>((res) => (resolveResync = res)),
    );
    await act(async () => {
      emitEvent('river-pilot-resync', {});
      await Promise.resolve();
    });
    // Cached Account A snapshot must clear immediately while Account B is loading.
    expect(host.textContent).toBe('none');

    await act(async () => {
      resolveResync({
        accounts: ['hosted'],
        billing: [
          {
            ...UPGRADEABLE_SNAPSHOT,
            signIn: 2,
            plan: UPGRADEABLE_SNAPSHOT.availablePlans![0],
          },
        ],
      });
      await Promise.resolve();
    });
    expect(host.textContent).toBe('pilot_pro:2');

    // Account switch arriving BEFORE the in-flight resync fetch resolves MUST still
    // invalidate the stale resync response and trigger a replacement read for epoch 3.
    let resolveStaleResync!: (v: ProviderBillingList) => void;
    backendMock
      .mockImplementationOnce(
        () => new Promise<ProviderBillingList>((res) => (resolveStaleResync = res)),
      )
      .mockResolvedValueOnce({
        accounts: ['hosted'],
        billing: [{ ...FREE_SNAPSHOT, signIn: 3 }],
      });
    await act(async () => {
      emitEvent('river-pilot-resync', {});
      await Promise.resolve();
      emitEvent('river-pilot-sign-in', { account: 'hosted', signIn: 3, ready: true });
      resolveStaleResync({ accounts: ['hosted'], billing: [] });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(host.textContent).toBe('pilot_free:3');

    // Unmounting mid-read clears the cache, drops the abandoned response, and
    // does NOT retry while unobserved so an account switch while Settings is
    // closed never flashes the previous user's plan on a delayed remount.
    let resolveAbandoned!: (v: ProviderBillingList) => void;
    backendMock.mockImplementationOnce(
      () => new Promise<ProviderBillingList>((res) => (resolveAbandoned = res)),
    );
    const pendingRefresh = refreshProviderBilling();
    act(() => {
      root.unmount();
    });
    const callsBeforeResolve = backendMock.mock.calls.length;
    await act(async () => {
      resolveAbandoned({ accounts: ['hosted'], billing: [{ ...FREE_SNAPSHOT, signIn: 3 }] });
      await pendingRefresh;
      await Promise.resolve();
    });
    expect(backendMock.mock.calls.length).toBe(callsBeforeResolve);

    root = createRoot(host);
    let resolveRemount!: (v: ProviderBillingList) => void;
    backendMock.mockImplementationOnce(
      () => new Promise<ProviderBillingList>((res) => (resolveRemount = res)),
    );
    render(<Harness />);
    expect(host.textContent).toBe('none');
    await act(async () => {
      resolveRemount({
        accounts: ['hosted'],
        billing: [
          { ...UPGRADEABLE_SNAPSHOT, signIn: 4, plan: UPGRADEABLE_SNAPSHOT.availablePlans![0] },
        ],
      });
      await Promise.resolve();
    });
    expect(host.textContent).toBe('pilot_pro:4');

    // Older daemon rejecting `Unknown backend operation` leaves state cleanly empty.
    backendMock.mockRejectedValueOnce(new Error('Unknown backend operation: provider_billing'));
    await act(async () => {
      await refreshProviderBilling();
    });
    expect(host.textContent).toBe('none');
  });
});
