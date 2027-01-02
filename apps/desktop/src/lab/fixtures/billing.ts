import type {
  BillingAutoReload,
  BillingPlanView,
  BillingRefundSummary,
  ProviderBillingSnapshot,
  ProviderLimits,
} from '../../types';

const usd = (dollars: number) => Math.round(dollars * 100) * 10_000;

const reload = (change: Partial<BillingAutoReload> = {}): BillingAutoReload => ({
  eligible: true,
  enabled: true,
  revision: 41,
  thresholdMicroUsd: usd(10),
  reloadAmountMicroUsd: usd(25),
  card: { brand: 'visa', last4: '4242', expMonth: 8, expYear: 2028 },
  pausedReason: null,
  consecutiveFailures: 0,
  nextAttemptAtMs: null,
  inFlightReload: false,
  limits: { minThresholdMicroUsd: usd(1), minReloadMicroUsd: usd(10), maxReloadMicroUsd: usd(500) },
  ...change,
});
const limit = (monthly: number | null, spent: number) => ({
  monthlyLimitMicroUsd: monthly === null ? null : usd(monthly),
  monthSpentMicroUsd: usd(spent),
  remainingMicroUsd: monthly === null ? null : usd(Math.max(0, monthly - spent)),
  resetsAtMs: Date.UTC(2027, 0, 1),
});
type RefundResult = NonNullable<BillingRefundSummary['latestResult']>;
const ended = (
  status: 'resolved' | 'declined',
  customerMessage: string | null = null,
): RefundResult => ({
  status,
  requestedMicroUsd: usd(15),
  // Two days ago: a result shows for 30.
  resolvedAtMs: Date.now() - 2 * 86_400_000,
  customerMessage,
});
const refund = (
  refundable: number,
  { pending, latestResult = null }: { pending?: number; latestResult?: RefundResult | null } = {},
): BillingRefundSummary => ({
  enabled: true,
  eligible: !pending && refundable >= 1,
  latestResult,
  refundableMicroUsd: usd(refundable),
  minRefundMicroUsd: usd(1),
  openRequest: pending ? { requestedMicroUsd: usd(pending), createdAtMs: Date.now() } : null,
});

/** An account on the free plan with money of its own on it. */
const account = (
  balance: number,
  change: Partial<ProviderBillingSnapshot> = {},
): ProviderBillingSnapshot => ({
  account: 'example',
  name: 'Example',
  signIn: 1,
  checkoutEnabled: true,
  paygEligible: true,
  minTopupUsd: 10,
  plan: {
    planId: 'free',
    displayName: 'Free plan',
    priceKind: 'free',
    includedCreditsMicroUsd: 0,
    allowPaygOverage: true,
    checkoutEnabled: false,
  },
  subscription: null,
  credits: {
    balanceMicroUsd: usd(balance),
    purchasedBalanceMicroUsd: usd(balance),
    hasPurchasedCredits: true,
    overagePaused: false,
  },
  availablePlans: [],
  canCheckoutSubscription: true,
  canCheckoutTopup: true,
  canOpenPortal: true,
  hasBillingHistory: true,
  billingControlsEnabled: true,
  supportUrl: 'https://example.com/support',
  // The service always sends one, and nothing is set up while it is unknown.
  spendLimit: limit(100, 25),
  ...change,
});

const window = (
  id: string,
  label: string,
  left: number,
  resetsInHours: number,
  seconds: number,
) => ({
  id,
  label,
  usedPercent: 100 - left,
  remainingPercent: left,
  resetsAt: new Date(Date.now() + resetsInHours * 3_600_000).toISOString(),
  windowSeconds: seconds,
});
const limits: ProviderLimits = {
  account: 'example',
  name: 'Example',
  signIn: 1,
  windows: [
    window('five_hour', '5-hour', 72, 3.2, 18_000),
    window('seven_day', 'Weekly', 84, 102, 604_800),
  ],
  pools: [
    {
      poolKey: 'free',
      label: 'Included in your free plan',
      windows: [
        window('five_hour', '5-hour', 72, 3.2, 18_000),
        window('seven_day', 'Weekly', 84, 102, 604_800),
      ],
    },
  ],
  primaryPoolKey: 'free',
  checkedAt: new Date().toISOString(),
};

const inUse = account(18.4, {
  spendLimit: limit(100, 25),
  autoReload: reload(),
  refundSummary: refund(18.4),
});

const noCredits = {
  balanceMicroUsd: 0,
  purchasedBalanceMicroUsd: 0,
  hasPurchasedCredits: false,
  overagePaused: false,
};
/** Has never bought credits, though every control is offered to it. */
const neverBought = account(0, {
  hasBillingHistory: false,
  credits: noCredits,
  spendLimit: limit(null, 0),
  autoReload: reload({
    enabled: false,
    card: null,
    thresholdMicroUsd: null,
    reloadAmountMicroUsd: null,
  }),
});
const limitReached = account(4.15, { spendLimit: limit(100, 100), autoReload: reload() });
const readyToTurnOn = account(7.4, {
  spendLimit: limit(100, 25),
  autoReload: reload({ enabled: false }),
  refundSummary: refund(7.4),
});

const off = { enabled: false } satisfies Partial<BillingAutoReload>;

/** Everything that buys something, on one account: credits, automatic reload and a plan. */
const sold = account(15, {
  spendLimit: limit(100, 25),
  autoReload: reload(off),
  availablePlans: [
    {
      planId: 'pro',
      displayName: 'Pro plan',
      priceKind: 'recurring',
      unitAmountCents: 2000,
      billingInterval: 'month',
      includedCreditsMicroUsd: 0,
      allowPaygOverage: true,
      checkoutEnabled: true,
    },
  ],
});
const notSold = { ...sold, billingCountryGate: { enforced: true, allowed: false } };

/** What the service says of a plan that records nothing, and of one that asks. */
export const RECORDS_NOTHING = 'Example doesn’t record your conversations on this plan.';
const UNLESS_SHARING =
  'Example doesn’t record your conversations on this plan unless you turn sharing back on.';
const plan = (displayName: string, dollars: number, traceNotice: string): BillingPlanView => ({
  planId: displayName.toLowerCase(),
  displayName: `${displayName} plan`,
  priceKind: 'recurring',
  unitAmountCents: dollars * 100,
  billingInterval: 'month',
  products: ['example'],
  includedCreditsMicroUsd: 0,
  allowPaygOverage: true,
  checkoutEnabled: true,
  traceNotice,
});
/** A plan to buy of each kind, by whether it records conversations: never, if asked to, always. */
const [pro, plus, basic] = [
  plan('Pro', 20, RECORDS_NOTHING),
  plan('Plus', 10, UNLESS_SHARING),
  plan('Basic', 5, 'This plan records your conversations.'),
];
const plansToBuy = account(0, {
  hasBillingHistory: false,
  credits: noCredits,
  billingControlsEnabled: false,
  availablePlans: [pro, plus, basic],
});
const onPlan = (current: BillingPlanView): ProviderBillingSnapshot => ({
  ...plansToBuy,
  hasBillingHistory: true,
  canChangeSubscription: true,
  plan: current,
  traceNotice: current.traceNotice,
  subscription: {
    id: 'example',
    planId: current.planId,
    rail: 'stripe',
    status: 'active',
    currentPeriodEndMs: Date.UTC(2027, 0, 30, 12),
    cancelAtPeriodEnd: false,
    products: current.products,
    planDisplayName: current.displayName,
  },
});

const settingsWith = (billing: ProviderBillingSnapshot, usage = [limits]) => ({
  config: {
    providers: [
      {
        id: 'example',
        name: 'Example',
        preset: 'example',
        api: 'responses' as const,
        baseUrl: 'https://models.example.com/v1',
        auth: 'bearer' as const,
        credential: 'session:example',
      },
    ],
    signIns: {
      example: { name: 'Example', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
    },
  },
  commands: {
    sign_in_status: {
      signedIn: true,
      ready: true,
      requiresReauth: false,
      email: 'sam@example.com',
      plan: null,
      pending: false,
      error: null,
      codeSignIn: false,
      awaitingCode: false,
    },
  },
  backend: {
    models: {
      models: ['kimi-3.1-pro', 'deepseek-v4.1-flash', 'glm-5.3'].map((model) => ({
        api: 'responses',
        endpoint: 'example',
        id: `example/${model}`,
        model,
        provider: 'example',
        providerName: 'Example',
      })),
      errors: [],
      unavailable: [],
      providers: ['example'],
    },
    provider_limits: { accounts: ['example'], limits: usage },
    provider_billing: { accounts: ['example'], billing: [billing] },
    refresh_provider_billing: { accounts: ['example'], billing: [billing] },
  },
});

/** Settings with the account in each of these states. */
export const billingScenes = {
  inUse: settingsWith(inUse),
  neverBought: settingsWith(neverBought),
  limitReached: settingsWith(limitReached),
  readyToTurnOn: settingsWith(readyToTurnOn),
  sold: settingsWith(sold),
  notSold: settingsWith(notSold),
  plansToBuy: settingsWith(plansToBuy, []),
  onPro: settingsWith(onPlan(pro), []),
  onPlus: settingsWith(onPlan(plus), []),
};

export interface BillingState {
  title: string;
  billing: ProviderBillingSnapshot;
  /** Pressed once it shows, to open what the state is about. */
  press?: string[];
  /** Shows the prepaid balance as well. */
  balance?: boolean;
  /** Shows the prepaid balance alone. */
  only?: boolean;
  /** A change to automatic reload is on its way. */
  sending?: boolean;
}

/** The states of each control, by board. */
export const billingBoards: Record<string, BillingState[]> = {
  reload: [
    {
      title: 'Off, no card saved',
      billing: account(18.4, {
        autoReload: reload({
          ...off,
          card: null,
          thresholdMicroUsd: null,
          reloadAmountMicroUsd: null,
        }),
      }),
    },
    { title: 'Off, card saved', billing: account(18.4, { autoReload: reload(off) }) },
    {
      title: 'Turning it on, balance above the reload point',
      balance: true,
      billing: account(18.4, { autoReload: reload(off) }),
      press: ['Automatic reload'],
    },
    {
      title: 'Turning it on, balance already below, charge now chosen',
      balance: true,
      billing: account(7.4, { autoReload: reload(off) }),
      press: ['Automatic reload', 'Add $25 now'],
    },
    {
      title: 'Turning it on, balance already below, charge now not chosen',
      balance: true,
      billing: account(7.4, { autoReload: reload(off) }),
      press: ['Automatic reload'],
    },
    {
      title: 'Turning it on, no room for a reload in this month’s limit',
      balance: true,
      billing: account(7.4, { spendLimit: limit(100, 90), autoReload: reload(off) }),
      press: ['Automatic reload'],
    },
    {
      title: 'Turning it on soon after a reload, balance already below',
      balance: true,
      billing: account(7.4, {
        autoReload: reload({ ...off, nextAttemptAtMs: Date.now() + 9 * 60_000 }),
      }),
      press: ['Automatic reload'],
    },
    {
      title: 'Turning it on, and the saved card can’t be checked',
      balance: true,
      billing: account(18.4, { autoReload: reload(off), cardUnchecked: true }),
      press: ['Automatic reload'],
    },
    {
      title: 'Turning it on, sent and waiting for the answer',
      balance: true,
      billing: account(18.4, { autoReload: reload(off) }),
      press: ['Automatic reload'],
      sending: true,
    },
    { title: 'On', balance: true, billing: account(18.4, { autoReload: reload() }) },
  ],
  attention: [
    {
      title: 'Monthly limit reached (still on, waiting)',
      billing: account(4.15, { spendLimit: limit(100, 100), autoReload: reload() }),
    },
    {
      title: 'Card refused, final (off until the card is updated)',
      billing: account(4.15, {
        autoReload: reload({ ...off, pausedReason: 'payment_failed', consecutiveFailures: 3 }),
      }),
    },
    {
      title: 'Card refused once (still on, will retry)',
      billing: account(4.15, {
        autoReload: reload({ consecutiveFailures: 1, nextAttemptAtMs: Date.now() + 15 * 60_000 }),
      }),
    },
    {
      title: 'Bank wants confirmation',
      billing: account(4.15, {
        autoReload: reload({
          ...off,
          pausedReason: 'authentication_required',
          consecutiveFailures: 1,
        }),
      }),
    },
    {
      title: 'Turning it off was refused, or never sent',
      billing: account(18.4, {
        autoReload: reload(),
        stillOn: {
          certain: true,
          reason: 'Couldn’t reach billing. Check your connection, then try again.',
        },
      }),
    },
    {
      title: 'Turning it off got no answer',
      billing: account(18.4, {
        autoReload: reload(),
        stillOn: {
          certain: false,
          reason: 'Billing is briefly unavailable. Try again in a few minutes.',
        },
      }),
    },
    {
      title: 'Turning it on got no answer, and the account can’t be read',
      billing: account(7.4, { autoReload: reload(off), reloadUnsure: 'unread' }),
    },
    {
      title: 'Turning it on got no answer, and the account shows no change yet',
      billing: account(7.4, { autoReload: reload(off), reloadUnsure: 'pending' }),
    },
    {
      title: 'A payment is disputed',
      billing: account(4.15, { autoReload: reload({ ...off, pausedReason: 'dispute' }) }),
    },
    {
      title: 'Just turned off while a reload was in progress',
      billing: account(4.15, { autoReload: reload({ ...off, inFlightReload: true }) }),
    },
  ],
  country: [
    {
      title: 'Reload stopped: the card’s country',
      billing: account(4.15, {
        autoReload: reload({ ...off, pausedReason: 'country_card_not_supported' }),
      }),
    },
    {
      title: 'Reload stopped: the billing address’s country',
      billing: account(4.15, {
        autoReload: reload({ ...off, pausedReason: 'country_address_not_supported' }),
      }),
    },
    {
      title: 'Adding credits where they aren’t sold',
      balance: true,
      only: true,
      billing: account(0, {
        hasBillingHistory: false,
        credits: noCredits,
        billingCountryGate: { enforced: true, allowed: false },
      }),
    },
  ],
  unclear: [
    {
      title: 'An older service that doesn’t say how much was bought',
      balance: true,
      only: true,
      billing: account(0, { credits: { balanceMicroUsd: usd(15), overagePaused: false } }),
    },
  ],
  limit: [
    { title: 'Monthly spend limit, set', billing: account(18.4, { spendLimit: limit(100, 25) }) },
    { title: 'Monthly spend limit, none', billing: account(18.4, { spendLimit: limit(null, 25) }) },
    {
      title: 'Editing the limit',
      billing: account(18.4, { spendLimit: limit(100, 25) }),
      press: ['Edit…'],
    },
  ],
  refund: [
    {
      title: 'Credits that can be refunded',
      balance: true,
      billing: account(15, { refundSummary: refund(15) }),
    },
    {
      title: 'After choosing “Request a refund” (automatic reload is on)',
      balance: true,
      only: true,
      billing: account(15, { autoReload: reload(), refundSummary: refund(15) }),
      press: ['Request a refund'],
    },
    {
      title: 'Request sent',
      balance: true,
      billing: account(15, { refundSummary: refund(15, { pending: 15 }) }),
    },
    {
      title: 'Approved, with a message from staff',
      balance: true,
      billing: account(0, {
        refundSummary: refund(0, {
          latestResult: ended(
            'resolved',
            'We refunded $12.00, because $3.00 of these credits had been used.',
          ),
        }),
      }),
    },
    {
      title: 'Approved, no message, and more credits bought since',
      balance: true,
      billing: account(25, { refundSummary: refund(25, { latestResult: ended('resolved') }) }),
    },
    {
      title: 'Declined, with the reason staff entered',
      balance: true,
      billing: account(15, {
        refundSummary: refund(15, {
          latestResult: ended('declined', 'Your bank is already returning this payment.'),
        }),
      }),
    },
    {
      title: 'Declined, no reason entered',
      balance: true,
      billing: account(15, { refundSummary: refund(15, { latestResult: ended('declined') }) }),
    },
  ],
};
