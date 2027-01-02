// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act, type ReactElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  Config,
  ProviderLimits,
  ProviderPreset,
  ProviderReferral,
  SharingOffer,
} from '../src/types';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
if (typeof globalThis.ResizeObserver === 'undefined') {
  globalThis.ResizeObserver = class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
}

const mocked = vi.hoisted(() => ({
  offers: [] as unknown[],
  copied: [] as string[],
  copyFails: false,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));
vi.mock('../src/clipboard', () => ({
  copyText: vi.fn(async (text: string) => {
    if (mocked.copyFails) throw new Error('no clipboard');
    mocked.copied.push(text);
  }),
}));
vi.mock('../src/sharingOffers', async (original) => ({
  ...(await original<typeof import('../src/sharingOffers')>()),
  useSharingOffers: () => mocked.offers,
}));

import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { HISTORY_STORAGE, KEPT_STORAGE } from '../src/localHistory';
import { refreshProviderLimits, resetProviderLimitsForTest } from '../src/providerLimits';
import {
  activeBonus,
  REFERRAL_DISMISSED_KEY,
  referralPitch,
  referralProgress,
  refreshProviderReferrals,
  resetProviderReferralsForTest,
} from '../src/providerReferral';
import { InlineRecovery } from '../src/ProviderWallet';
import {
  ReferralCard,
  ReferralChip,
  ReferralLimitAction,
  ReferralUsageRow,
} from '../src/ReferralChip';
import { defaultConfig } from '../src/types';
import { StatusLimitsWidget } from '../src/UsageLimits';

const NOW = Date.parse('2027-01-02T12:00:00Z');

/** A free account's invite: two of five friends joined, one more signed up. */
const FREE: ProviderReferral = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 3,
  url: 'https://hosted.example/pilot/i/ada-7k2q',
  code: 'ada-7k2q',
  joined: 2,
  pending: 1,
  cap: 5,
  reward: { percent: 50, days: 30 },
  inviterRewarded: true,
  bonus: { percent: 100, expiresAt: '2027-01-26T09:00:00Z' },
  canClaim: false,
};

/** A paid account's: the friend gets the reward, this account does not. */
const PAID: ProviderReferral = {
  ...FREE,
  joined: 1,
  pending: 0,
  inviterRewarded: false,
  bonus: undefined,
};

const NAME_NOTICE = 'Your friend sees your name on the sign-in page.';

const LIMITS: ProviderLimits = {
  account: 'hosted',
  name: 'Hosted',
  signIn: 3,
  windows: [
    { id: 'five_hour', label: '5-hour', usedPercent: 82, remainingPercent: 18 },
    { id: 'seven_day', label: 'Weekly', usedPercent: 41, remainingPercent: 59 },
  ],
};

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
      auth: 'bearer',
      credential: 'session:hosted',
    },
  ],
};

/** What the host answers, by method; an `Error` is thrown. */
let answers: Record<string, unknown> = {};
let capabilities: string[] = ['provider_referral'];
let roots: { root: Root; host: HTMLElement }[] = [];

const invites = (...referrals: unknown[]) => ({
  accounts: ['hosted'],
  referrals,
});

async function settle() {
  for (let i = 0; i < 8; i++) {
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
    root.render(<DaemonCapabilities value={capabilities}>{element}</DaemonCapabilities>);
  });
  await settle();
  return host;
}

const chipIn = (host: HTMLElement) => host.querySelector<HTMLButtonElement>('.referral-chip');
const composer = (linked = false, current = 'hosted/example') => (
  <section className="composer">
    <div className="composer-controls">
      <button className="model-button" aria-label="Model">
        Example
      </button>
      <ReferralChip config={config} current={current} linked={linked} />
    </div>
  </section>
);

async function click(element: Element | null | undefined) {
  expect(element).toBeTruthy();
  await act(async () => {
    (element as HTMLElement).click();
  });
  await settle();
}

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

const button = (root: ParentNode, text: string) =>
  [...root.querySelectorAll<HTMLButtonElement>('button')].find(
    (candidate) => candidate.textContent?.trim() === text,
  );

const calls = (method: string) =>
  vi.mocked(backend).mock.calls.filter(([called]) => called === method);

beforeEach(() => {
  localStorage.clear();
  answers = { provider_referral: invites(FREE) };
  capabilities = ['provider_referral'];
  mocked.offers = [];
  mocked.copied = [];
  mocked.copyFails = false;
  vi.mocked(backend).mockImplementation(async (method: string) => {
    const answer = answers[method];
    if (answer instanceof Error) throw answer;
    return answer;
  });
});

afterEach(() => {
  for (const { root, host } of roots) {
    act(() => root.unmount());
    host.remove();
  }
  roots = [];
  resetProviderReferralsForTest();
  resetProviderLimitsForTest();
  vi.mocked(backend).mockReset();
  vi.useRealTimers();
});

describe('what an invite says', () => {
  it('takes every number from the service’s answer', () => {
    expect(referralPitch(FREE)).toBe(
      'Share your link. When a friend signs up and starts using River Pilot, you both get +50% usage for 30 days. Bonuses stack for up to 5 friends.',
    );
    const other = { ...FREE, cap: 3, reward: { percent: 25, days: 1 } };
    expect(referralPitch(other)).toContain('you both get +25% usage for 1 day.');
    expect(referralPitch(other)).toContain('up to 3 friends');
    expect(referralPitch({ ...FREE, cap: 1 })).not.toContain('stack');
    expect(referralProgress(FREE)).toBe('2 of 5 friends joined · 1 pending');
    expect(referralProgress({ ...FREE, joined: 9, pending: 0 })).toBe('5 of 5 friends joined');
  });

  it('says only what the friend gets when this account gets nothing', () => {
    const pitch = referralPitch(PAID);
    expect(pitch).toBe(
      'Share your link. When a friend signs up and starts using River Pilot, they get +50% usage for 30 days.',
    );
    expect(pitch).not.toContain('you both');
    expect(pitch).not.toContain('stack');
    expect(referralProgress(PAID)).toBe('1 friend joined');
    expect(referralProgress({ ...PAID, joined: 0 })).toBe('0 friends joined');
  });

  it('counts the days a bonus has left, and drops one that ended', () => {
    expect(activeBonus(FREE, NOW)).toEqual({ amount: '+100% usage', left: '24 days left' });
    const ends = Date.parse(FREE.bonus!.expiresAt);
    expect(activeBonus(FREE, ends - 60_000)?.left).toBe('ends today');
    expect(activeBonus(FREE, ends)).toBeUndefined();
    expect(activeBonus(PAID, NOW)).toBeUndefined();
  });

  it('never names tokens or money', async () => {
    answers.provider_referral = invites({ ...FREE, canClaim: true });
    const host = await mount(composer());
    await click(chipIn(host));
    expect(host.textContent).not.toMatch(/\$|token|credit/i);
  });
});

describe('the composer’s invite chip', () => {
  it('shows for a free account and opens the invite in full', async () => {
    vi.useFakeTimers({ now: NOW });
    const host = await mount(composer());
    const chip = chipIn(host)!;
    expect(chip.getAttribute('aria-label')).toBe('Invite · get more usage');
    expect(chip.getAttribute('aria-haspopup')).toBe('dialog');
    expect(chip.getAttribute('aria-expanded')).toBe('false');
    expect(chip.title).toContain('+50% usage for 30 days for you both');
    expect(chip.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true');
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    expect(calls('provider_referral')).toEqual([['provider_referral', {}]]);

    await click(chip);
    expect(chip.getAttribute('aria-expanded')).toBe('true');
    const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
    const heading = document.getElementById(dialog.getAttribute('aria-labelledby')!);
    expect(heading?.textContent).toBe('Give usage, get usage');
    expect(document.activeElement).toBe(dialog);
    expect(dialog.textContent).toContain('you both get +50% usage for 30 days');
    expect(dialog.querySelector('code')?.textContent).toBe(FREE.url);
    // A narrow popover shortens the link before its code, never the code.
    expect(dialog.querySelector('code .referral-link-code')?.textContent).toBe(FREE.code);
    expect(dialog.textContent).toContain('2 of 5 friends joined · 1 pending');
    expect(dialog.textContent).toContain('+100% usage active');
    expect(dialog.textContent).toContain('Your friend sees your name on the sign-in page.');
    const steps = dialog.querySelectorAll('.referral-steps span');
    expect(steps).toHaveLength(5);
    expect(dialog.querySelectorAll('.referral-steps span[data-filled]')).toHaveLength(2);
    // This account may not enter a code.
    expect(button(dialog, 'Have an invite code?')).toBeUndefined();
  });

  it('copies the link and says so, then offers it again', async () => {
    vi.useFakeTimers();
    const host = await mount(composer());
    await click(chipIn(host));
    const copy = button(host, 'Copy link')!;
    expect(copy.querySelector('[aria-live="polite"]')).not.toBeNull();
    await click(copy);
    expect(mocked.copied).toEqual([FREE.url]);
    expect(copy.textContent).toBe('Copied');
    expect(copy.dataset.state).toBe('copied');
    await act(async () => {
      vi.advanceTimersByTime(2_100);
    });
    expect(copy.textContent).toBe('Copy link');

    mocked.copyFails = true;
    await click(copy);
    expect(copy.textContent).toBe('Couldn’t copy');
    expect(mocked.copied).toEqual([FREE.url]);
  });

  it('says only what the friend gets for a paid account', async () => {
    answers.provider_referral = invites(PAID);
    const host = await mount(composer());
    const chip = chipIn(host)!;
    expect(chip.getAttribute('aria-label')).toBe('Invite a friend');
    expect(chip.title).toContain('for your friend');
    await click(chip);
    const dialog = host.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog.textContent).toContain('Give a friend more usage');
    expect(dialog.textContent).toContain('they get +50% usage for 30 days');
    expect(dialog.textContent).not.toContain('you both');
    expect(dialog.textContent).not.toContain('get more usage');
    expect(dialog.textContent).toContain('1 friend joined');
    expect(dialog.querySelector('.referral-steps')).toBeNull();
    expect(dialog.textContent).not.toContain('active');
  });

  it('closes on Escape and hands focus back to the chip', async () => {
    const host = await mount(composer());
    const chip = chipIn(host)!;
    await click(chip);
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(chip);
    // And on a press outside it.
    await click(chip);
    await act(async () => {
      host
        .querySelector('.model-button')!
        .dispatchEvent(new Event('pointerdown', { bubbles: true }));
    });
    expect(host.querySelector('[role="dialog"]')).toBeNull();
  });

  it('shows nothing while the service gives no invite', async () => {
    const nothing: unknown[] = [
      invites(),
      { accounts: [], referrals: [] },
      undefined,
      null,
      'garbage',
      { referrals: 'no' },
      // Each of these is not an invite.
      invites({ ...FREE, url: 'http://hosted.example/i/x' }),
      invites({ ...FREE, url: undefined }),
      invites({ ...FREE, code: '' }),
      invites({ ...FREE, cap: 0 }),
      invites({ ...FREE, joined: -1 }),
      invites({ ...FREE, reward: null }),
      invites({ ...FREE, reward: { percent: 0, days: 30 } }),
      invites({ ...FREE, reward: { percent: '$5', days: 30 } }),
      invites(null),
      new Error('network down'),
    ];
    for (const answer of nothing) {
      resetProviderReferralsForTest();
      answers.provider_referral = answer;
      const host = await mount(composer());
      expect(chipIn(host), JSON.stringify(answer)).toBeNull();
      expect(host.querySelector('.composer-offer')).toBeNull();
    }
  });

  it('asks nothing of, and shows nothing from, a daemon without the capability', async () => {
    capabilities = ['provider_offer', 'provider_limits'];
    const host = await mount(
      <>
        {composer()}
        <ReferralCard account="hosted" />
        <ReferralLimitAction account="hosted" />
        <ReferralUsageRow account="hosted" nowOverride={NOW} />
      </>,
    );
    expect(host.querySelector('[class*="referral"]')).toBeNull();
    expect(calls('provider_referral')).toEqual([]);
  });

  it('shows nothing from a daemon that names the capability and does not know the call', async () => {
    answers.provider_referral = new Error('Unknown backend operation: provider_referral');
    const host = await mount(composer());
    expect(chipIn(host)).toBeNull();
  });

  it('keeps a bonus that does not read out of an invite that does', async () => {
    answers.provider_referral = invites({ ...FREE, bonus: { percent: 100, expiresAt: 'soon' } });
    const host = await mount(composer());
    await click(chipIn(host));
    expect(host.textContent).toContain('2 of 5 friends joined');
    expect(host.textContent).not.toContain('active');
  });

  it('is not shown for a thread on a linked host', async () => {
    const host = await mount(composer(true));
    expect(chipIn(host)).toBeNull();
  });

  it('shows the thread’s own account’s invite, else the first', async () => {
    const other = { ...PAID, account: 'other', name: 'Other', url: 'https://other.example/i/o' };
    answers.provider_referral = { accounts: ['other', 'hosted'], referrals: [other, FREE] };
    const own = await mount(composer(false, 'hosted/example'));
    expect(chipIn(own)!.getAttribute('aria-label')).toBe('Invite · get more usage');
    const elsewhere = await mount(composer(false, 'openai/gpt-5.5'));
    expect(chipIn(elsewhere)!.getAttribute('aria-label')).toBe('Invite a friend');
  });

  it('gives its place to the offer chip while an offer shows', async () => {
    const offer: SharingOffer = {
      account: 'hosted',
      name: 'Hosted',
      signIn: 3,
      offered: true,
      enabled: false,
      version: 1,
      revision: 0,
      title: 'Share traces',
      disclosure: 'Disclosure',
      asked: false,
      promotion: {
        title: 'Free Kimi 3.1 Pro',
        label: 'Launch offer',
        text: 'Try it free',
        models: ['kimi-3.1-pro'],
      },
    };
    mocked.offers = [offer];
    const host = await mount(composer());
    expect(chipIn(host)).toBeNull();
    // Once the offer was seen, the invite takes the place.
    localStorage.setItem('river-pilot-offers-seen', JSON.stringify([offer.promotion!.title]));
    const after = await mount(composer());
    expect(chipIn(after)).not.toBeNull();
  });

  it('collapses to its icon in a narrow composer as the offer chip does, keeping its name', async () => {
    const style = document.createElement('style');
    const css = ['style.css', 'composer.css']
      .map((file) => readFileSync(`${import.meta.dirname}/../src/${file}`, 'utf8'))
      .join('\n');
    style.textContent = css;
    document.head.append(style);
    try {
      const host = await mount(composer());
      const chip = chipIn(host)!;
      // It is the offer chip's pill in the offer chip's slot, so every rule that collapses that
      // one at each composer width collapses this one: the title goes, the glyph stays.
      expect(chip.classList.contains('model-offer-pill')).toBe(true);
      expect(chip.parentElement!.classList.contains('composer-offer')).toBe(true);
      const title = chip.querySelector<HTMLElement>('.model-offer-title')!;
      expect(title.textContent).toBe('Invite · get more usage');
      expect(chip.querySelector('svg.referral-chip-icon')).not.toBeNull();
      expect(chip.querySelector('.model-offer-try')).toBeNull();
      const computed = getComputedStyle(title);
      expect(computed.overflow).toBe('hidden');
      expect(computed.textOverflow).toBe('ellipsis');
      // The narrow rules hide exactly the part this chip has, inside a container query.
      const narrow = css.slice(css.indexOf('@container composer (max-width: 540px)'));
      expect(narrow).toMatch(
        /\.composer-controls \.model-offer-title,\s*\.composer-controls \.model-offer-try \{\s*display: none;/,
      );
      expect(chip.getAttribute('aria-label')).toBe('Invite · get more usage');
      // Its popover never outgrows the composer.
      expect(css).toMatch(/\.referral-popover \{[^}]*width: min\(340px, calc\(100cqi - 20px\)\)/);
    } finally {
      style.remove();
    }
  });
});

describe('hiding the chip', () => {
  it('hides it from the composer and keeps that for the next window', async () => {
    const host = await mount(composer());
    await click(chipIn(host));
    const hide = button(host, 'Hide from composer')!;
    expect(hide.title).toContain('usage limits and in Settings');
    await click(hide);
    expect(chipIn(host)).toBeNull();
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(host.querySelector('.model-button'));
    expect(localStorage.getItem(REFERRAL_DISMISSED_KEY)).toBe('1');
    // A preference, kept when local history is deleted.
    expect(KEPT_STORAGE).toContain(REFERRAL_DISMISSED_KEY);
    expect(HISTORY_STORAGE).not.toContain(REFERRAL_DISMISSED_KEY);

    const next = await mount(composer());
    expect(chipIn(next)).toBeNull();
    // The invite is still in the usage limits and in Settings.
    const elsewhere = await mount(
      <>
        <ReferralUsageRow account="hosted" nowOverride={NOW} />
        <ReferralCard account="hosted" />
      </>,
    );
    expect(elsewhere.querySelector('.referral-usage-row')).not.toBeNull();
    expect(elsewhere.querySelector('.referral-card')).not.toBeNull();
  });

  it('brings it back while a usage limit is reached', async () => {
    localStorage.setItem(REFERRAL_DISMISSED_KEY, '1');
    answers.provider_limits = { accounts: ['hosted'], limits: [LIMITS] };
    const host = await mount(composer());
    expect(chipIn(host)).toBeNull();
    expect(calls('provider_limits')).toHaveLength(1);

    const reached = {
      ...LIMITS,
      windows: [{ ...LIMITS.windows[0], usedPercent: 100, remainingPercent: 0 }, LIMITS.windows[1]],
    };
    answers.provider_limits = { accounts: ['hosted'], limits: [reached] };
    await act(() => refreshProviderLimits(true));
    expect(chipIn(host)).not.toBeNull();

    // Another account's limit is not this invite's.
    answers.provider_limits = {
      accounts: ['other'],
      limits: [{ ...reached, account: 'other' }],
    };
    await act(() => refreshProviderLimits(true));
    expect(chipIn(host)).toBeNull();
  });
});

describe('entering a friend’s code', () => {
  const open = async () => {
    answers.provider_referral = invites({ ...FREE, canClaim: true, bonus: undefined });
    const host = await mount(composer());
    await click(chipIn(host));
    await click(button(host, 'Have an invite code?'));
    const input = host.querySelector<HTMLInputElement>('.referral-claim input')!;
    return { host, input };
  };

  it('discards a draft when the account signs in again', async () => {
    const { host, input } = await open();
    await type(input, 'friend-77');
    answers.provider_referral = invites({ ...FREE, signIn: 4, canClaim: true });
    await act(refreshProviderReferrals);
    expect(host.querySelector('.referral-claim')).toBeNull();
    await click(button(host, 'Have an invite code?'));
    expect(host.querySelector<HTMLInputElement>('.referral-claim input')?.value).toBe('');
  });

  it('does not let a delayed read undo a successful claim when the next read fails', async () => {
    const { host, input } = await open();
    let finish!: (answer: unknown) => void;
    answers.provider_referral = new Promise((resolve) => {
      finish = resolve;
    });
    const read = refreshProviderReferrals();
    answers.provider_referral_claim = { referral: { ...FREE, canClaim: false, pending: 0 } };
    answers.provider_referral = new Error('temporarily offline');
    await type(input, 'friend-77');
    await click(button(host, 'Apply'));
    await act(async () => {
      finish(invites({ ...FREE, canClaim: true }));
      await read;
    });
    expect(host.textContent).not.toContain('pending');
  });

  it('is offered only to an account that may', async () => {
    const host = await mount(composer());
    await click(chipIn(host));
    expect(button(host, 'Have an invite code?')).toBeUndefined();
    expect(host.querySelector('.referral-claim')).toBeNull();
  });

  it('labels its field, focuses it, and sends nothing for an empty code', async () => {
    const { host, input } = await open();
    expect(document.activeElement).toBe(input);
    expect(host.querySelector(`label[for="${input.id}"]`)?.textContent).toBe('Invite code or link');
    const apply = button(host, 'Apply')!;
    expect(apply.disabled).toBe(true);
    await type(input, '   ');
    expect(apply.disabled).toBe(true);
    expect(calls('provider_referral_claim')).toEqual([]);
  });

  it.each([
    ['invalid_code', 'That code isn’t valid. Check it and try again.'],
    ['not_eligible', 'Invite codes are for new accounts. This account can’t use one.'],
    ['already_referred', 'This account already used an invite code.'],
    ['self_referral', 'You can’t use your own invite code.'],
    ['something_new', 'Couldn’t check the code. Try again.'],
  ])('says why the service refused it: %s', async (error, message) => {
    const { host, input } = await open();
    answers.provider_referral_claim = { error };
    await type(input, ' friend-77 ');
    await click(button(host, 'Apply'));
    expect(calls('provider_referral_claim')).toEqual([
      ['provider_referral_claim', { account: 'hosted', signIn: 3, code: 'friend-77' }],
    ]);
    const alert = host.querySelector<HTMLElement>('[role="alert"]')!;
    expect(alert.textContent).toBe(message);
    expect(input.getAttribute('aria-invalid')).toBe('true');
    expect(input.getAttribute('aria-describedby')).toBe(alert.id);
    // The code stays to be corrected, and the message goes as it is.
    expect(input.value).toBe(' friend-77 ');
    await type(input, 'friend-78');
    expect(host.querySelector('[role="alert"]')).toBeNull();
  });

  it.each([
    ['the link', 'https://hosted.example/pilot/i/friend-77'],
    ['with space around it', '  https://hosted.example/pilot/i/friend-77\n'],
    ['with a trailing slash', 'https://hosted.example/pilot/i/friend-77/'],
    ['with a query and a fragment', 'https://hosted.example/pilot/i/friend-77?from=chat/1#top'],
    ['without its scheme', 'hosted.example/pilot/i/friend-77'],
  ])('takes a pasted invite link for the code in it: %s', async (_, pasted) => {
    const { host, input } = await open();
    answers.provider_referral_claim = { referral: { ...FREE, canClaim: false } };
    await type(input, pasted);
    await click(button(host, 'Apply'));
    expect(calls('provider_referral_claim')).toEqual([
      ['provider_referral_claim', { account: 'hosted', signIn: 3, code: 'friend-77' }],
    ]);
    expect(host.querySelector('[role="status"]')?.textContent).toContain('Code applied.');
  });

  it('says so when the host could not ask, without reporting an error', async () => {
    const { host, input } = await open();
    answers.provider_referral_claim = new Error('hosted did not take the code: HTTP 500');
    await type(input, 'friend-77');
    await click(button(host, 'Apply'));
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(
      'Couldn’t check the code. Try again.',
    );
    expect(host.textContent).not.toContain('HTTP 500');
  });

  it('shows the invite as the service holds it once the code is taken', async () => {
    const { host, input } = await open();
    const taken = { ...FREE, canClaim: false, bonus: undefined, pending: 0 };
    answers.provider_referral_claim = { referral: taken };
    answers.provider_referral = invites(taken);
    await type(input, 'friend-77');
    await click(button(host, 'Apply'));
    expect(host.querySelector('[role="alert"]')).toBeNull();
    expect(host.querySelector('[role="status"]')?.textContent).toBe(
      'Code applied. You get +50% usage for 30 days once you’ve started using River Pilot.',
    );
    expect(host.querySelector('.referral-claim')).toBeNull();
    expect(host.textContent).toContain('2 of 5 friends joined');
    expect(host.textContent).not.toContain('pending');
    // Read again, with the limits the code may have changed.
    expect(calls('provider_referral').length).toBeGreaterThan(1);
  });
});

const preset = {
  id: 'hosted',
  name: 'Hosted',
  connect: 'sign-in',
  signIn: 'hosted',
  referral: { url: 'https://hosted.example/v1/account/referral' },
  providers: [config.providers.at(-1)!],
} as unknown as ProviderPreset;

const recovery = (text: string) => (
  <InlineRecovery
    source={{
      threadId: 'failed-thread',
      model: 'hosted/example',
      privacyLocked: false,
      config: { providers: [config.providers.at(-1)!], signIns: {} },
    }}
    text={text}
    openProviders={vi.fn()}
    fail={vi.fn()}
  />
);
const QUOTA = 'responses: HTTP 429: {"error":{"code":"quota_exhausted"}}';

it('tells a screen reader on every copy button that the friend sees a name', async () => {
  const host = await mount(
    <>
      <ReferralLimitAction account="hosted" />
      <ReferralUsageRow account="hosted" nowOverride={NOW} />
      <ReferralCard account="hosted" />
    </>,
  );
  const copies = [...host.querySelectorAll('button')].filter((b) => /^Copy/.test(b.textContent));
  expect(
    copies.map((b) => document.getElementById(b.getAttribute('aria-describedby')!)?.textContent),
  ).toEqual([NAME_NOTICE, NAME_NOTICE, NAME_NOTICE]);
});

describe('the card a reached limit shows', () => {
  it('offers the invite to an account that gets the reward', async () => {
    const host = await mount(<ReferralLimitAction account="hosted" />);
    expect(host.textContent).toContain('Want more usage?');
    expect(host.textContent).not.toMatch(/\bnow\b/i);
    expect(host.textContent).toContain(NAME_NOTICE);
    expect(host.textContent).toContain(
      'When they sign up and start using it, you both get +50% usage for 30 days.',
    );
    await click(button(host, 'Copy invite link'));
    expect(mocked.copied).toEqual([FREE.url]);
    expect(button(host, 'Copied')).toBeDefined();
  });

  it('offers nothing to an account that gets none, or has no invite', async () => {
    answers.provider_referral = invites(PAID);
    expect((await mount(<ReferralLimitAction account="hosted" />)).textContent).toBe('');
    resetProviderReferralsForTest();
    answers.provider_referral = invites();
    expect((await mount(<ReferralLimitAction account="hosted" />)).textContent).toBe('');
    resetProviderReferralsForTest();
    answers.provider_referral = invites(FREE);
    expect((await mount(<ReferralLimitAction account="other" />)).textContent).toBe('');
  });

  it('stands on a turn that failed on its quota, with nothing else to offer', async () => {
    answers.provider_presets = [preset];
    const host = await mount(recovery(QUOTA));
    const card = host.querySelector('.error-overflow-actions')!;
    expect(card.querySelector('.referral-limit-action')).not.toBeNull();
    expect(button(card, 'Copy invite link')).toBeDefined();
  });

  it('leaves that card as it was for any other error, a paid account, or an older daemon', async () => {
    answers.provider_presets = [preset];
    const other = await mount(recovery('responses: HTTP 500: {"error":{"code":"server_error"}}'));
    expect(other.textContent).toBe('');

    resetProviderReferralsForTest();
    answers.provider_referral = invites(PAID);
    expect((await mount(recovery(QUOTA))).textContent).toBe('');

    resetProviderReferralsForTest();
    answers.provider_referral = invites(FREE);
    capabilities = [];
    expect((await mount(recovery(QUOTA))).textContent).toBe('');
  });
});

describe('the status bar’s usage limits', () => {
  it('shows the bonus and its days left, with the link, under the meters', async () => {
    const host = await mount(
      <StatusLimitsWidget
        activeAccount="hosted"
        openEndpoints={vi.fn()}
        limitsOverride={[LIMITS]}
        nowOverride={NOW}
        defaultOpen
      />,
    );
    expect(host.querySelector('.usage-limits-chip')).not.toBeNull();
    const row = document.querySelector<HTMLElement>('.usage-limits-menu .referral-usage-row')!;
    expect(row.textContent).toContain('Invite bonus: +100% usage · 24 days left');
    expect(row.textContent).toContain(NAME_NOTICE);
    const copy = button(row, 'Copy invite link')!;
    expect(copy.getAttribute('role')).toBe('menuitem');
    await click(copy);
    expect(mocked.copied).toEqual([FREE.url]);
    expect(document.querySelector('.usage-limits-menu')!.textContent).not.toContain('$');
  });

  it('says what an invite gives while no bonus is held', async () => {
    const free = await mount(
      <ReferralUsageRow account="hosted" nowOverride={Date.parse('2028-01-01T00:00:00Z')} />,
    );
    expect(free.textContent).toContain('Invite a friend: you both get +50% usage for 30 days');
    resetProviderReferralsForTest();
    answers.provider_referral = invites(PAID);
    const paid = await mount(<ReferralUsageRow account="hosted" nowOverride={NOW} />);
    expect(paid.textContent).toContain('Invite a friend: they get +50% usage for 30 days');
    expect(paid.textContent).not.toContain('you both');
  });

  it('adds nothing for an account with no invite', async () => {
    answers.provider_referral = invites();
    await mount(
      <StatusLimitsWidget
        activeAccount="hosted"
        openEndpoints={vi.fn()}
        limitsOverride={[LIMITS]}
        nowOverride={NOW}
        defaultOpen
      />,
    );
    expect(document.querySelector('.usage-limits-menu')).not.toBeNull();
    expect(document.querySelector('.referral-usage-row')).toBeNull();
  });
});

describe('an account that has used all its invites', () => {
  const FULL = { ...FREE, joined: 5, pending: 1, bonus: { ...FREE.bonus!, percent: 250 } };
  const PAID_FULL = { ...PAID, joined: 5, pending: 1 };
  const everywhere = (
    <>
      {composer()}
      <ReferralLimitAction account="hosted" />
      <ReferralUsageRow account="hosted" nowOverride={NOW} />
      <ReferralCard account="hosted" />
    </>
  );
  const expectNoOffer = (host: HTMLElement, url: string) => {
    expect(chipIn(host)).toBeNull();
    expect(host.querySelector('.referral-limit-action')).toBeNull();
    expect(
      [...host.querySelectorAll('button')].filter((b) => /copy|invite/i.test(b.textContent)),
    ).toEqual([]);
    expect(host.textContent).not.toContain(url);
    expect(host.textContent).not.toMatch(/share|invite a friend|for 30 days|pending/i);
    expect(host.textContent).not.toContain(NAME_NOTICE);
  };

  it('is offered nothing more, and still sees the bonus it holds', async () => {
    vi.useFakeTimers({ now: NOW });
    answers.provider_referral = invites(FULL);
    const host = await mount(everywhere);
    expectNoOffer(host, FULL.url);
    expect(host.querySelector('.referral-usage-row')?.textContent).toBe(
      'Invite bonus: +250% usage · 24 days left',
    );
    const card = host.querySelector('.referral-card')!;
    expect(card.textContent).toContain('5 of 5 friends joined');
    expect(card.textContent).toContain('+250% usage active, 24 days left');
  });

  it('is offered nothing more once the bonus ended', async () => {
    answers.provider_referral = invites({ ...FULL, bonus: undefined });
    const host = await mount(everywhere);
    expectNoOffer(host, FULL.url);
    expect(host.querySelector('.referral-usage-row')).toBeNull();
  });

  it('is the same for a paid account', async () => {
    answers.provider_referral = invites(PAID_FULL);
    const host = await mount(everywhere);
    expectNoOffer(host, PAID_FULL.url);
    expect(host.querySelector('.referral-usage-row')).toBeNull();
    expect(host.querySelector('.referral-card')?.textContent).toContain('5 friends joined');
  });

  it('adds nothing to a turn that failed on its quota', async () => {
    answers.provider_presets = [preset];
    answers.provider_referral = invites(FULL);
    expect((await mount(recovery(QUOTA))).innerHTML).toBe('');
  });

  it('does not bring a hidden chip back at a reached limit, or put another account’s there', async () => {
    localStorage.setItem(REFERRAL_DISMISSED_KEY, '1');
    answers.provider_limits = {
      accounts: ['hosted'],
      limits: [
        {
          ...LIMITS,
          windows: [{ ...LIMITS.windows[0], usedPercent: 100, remainingPercent: 0 }],
        },
      ],
    };
    answers.provider_referral = invites(FULL);
    expect(chipIn(await mount(composer()))).toBeNull();

    localStorage.clear();
    resetProviderReferralsForTest();
    answers.provider_referral = {
      accounts: ['hosted', 'other'],
      referrals: [FULL, { ...FREE, account: 'other' }],
    };
    expect(chipIn(await mount(composer()))).toBeNull();
    // A thread on neither account takes the first that can still invite.
    expect(chipIn(await mount(composer(false, 'openai/gpt-5.5')))).not.toBeNull();
  });

  it('loses an open popover with its chip, which does not come back open', async () => {
    const host = await mount(composer());
    await click(chipIn(host));
    expect(host.querySelector('[role="dialog"]')).not.toBeNull();
    answers.provider_referral = invites(FULL);
    await act(refreshProviderReferrals);
    expect(chipIn(host)).toBeNull();
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    answers.provider_referral = invites(FREE);
    await act(refreshProviderReferrals);
    expect(chipIn(host)).not.toBeNull();
    expect(host.querySelector('[role="dialog"]')).toBeNull();
  });

  it('may still enter a friend’s code in Settings', async () => {
    answers.provider_referral = invites({ ...FULL, canClaim: true });
    const host = await mount(<ReferralCard account="hosted" />);
    expect(button(host, 'Have an invite code?')).toBeDefined();
    expect(button(host, 'Copy link')).toBeUndefined();
  });
});

describe('a bonus while a view stays open', () => {
  const ENDS = Date.parse(FREE.bonus!.expiresAt);
  /** The service cannot be reached: the host names the account and holds nothing new. */
  const unreachable = { accounts: ['hosted'], referrals: [], transient: { hosted: FREE.signIn } };
  const advance = async (ms: number) => {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(ms);
    });
  };

  it('counts its days down without being opened again', async () => {
    vi.useFakeTimers({ now: NOW });
    const host = await mount(<ReferralCard account="hosted" />);
    expect(host.textContent).toContain('+100% usage active, 24 days left');
    await advance(24 * 3_600_000);
    expect(host.textContent).toContain('+100% usage active, 23 days left');
    expect(host.textContent).not.toContain('24 days left');
  });

  it('stops showing it the moment it ends, though the service cannot be read', async () => {
    // Between two of the clock's 30-second ticks, so only the tick at its end can take it away.
    vi.useFakeTimers({ now: ENDS - 285_000 });
    const host = await mount(
      <>
        <ReferralCard account="hosted" />
        {composer()}
        <ReferralUsageRow account="hosted" />
      </>,
    );
    await click(chipIn(host));
    const shown = () => ({
      card: host.querySelector('.referral-card')!.textContent,
      popover: host.querySelector('.referral-popover')!.textContent,
      row: host.querySelector('.referral-usage-row')!.textContent,
    });
    expect(shown().card).toContain('+100% usage active, ends today');
    expect(shown().popover).toContain('+100% usage active, ends today');
    expect(shown().row).toContain('Invite bonus: +100% usage · ends today');

    // From here on every read fails, and the invite read before is what stays.
    answers.provider_referral = unreachable;
    const asked = calls('provider_referral').length;
    await advance(284_999);
    expect(Date.now()).toBe(ENDS - 1);
    expect(shown().card).toContain('+100% usage active');
    expect(shown().row).toContain('Invite bonus');

    await advance(1);
    expect(Date.now()).toBe(ENDS);
    for (const text of [shown().card, shown().popover]) {
      expect(text).toContain('2 of 5 friends joined · 1 pending');
      expect(text).toContain(FREE.url);
      expect(text).not.toContain('active');
      expect(text).not.toContain('ends today');
    }
    expect(shown().row).toContain('Invite a friend: you both get +50% usage for 30 days');
    expect(shown().row).not.toContain('Invite bonus');

    // And it stays away while the service still cannot be read.
    await advance(11 * 60_000);
    expect(calls('provider_referral').length).toBeGreaterThan(asked);
    expect(shown().card).toContain(FREE.url);
    expect(shown().card).not.toContain('active');
  });

  it('follows a fixed time where one is given, and starts no clock', async () => {
    vi.useFakeTimers({ now: ENDS + 3_600_000 });
    const host = await mount(<ReferralUsageRow account="hosted" nowOverride={NOW} />);
    expect(host.textContent).toContain('Invite bonus: +100% usage · 24 days left');
    await advance(3_600_000);
    expect(host.textContent).toContain('24 days left');
  });
});

describe('Settings', () => {
  it('shows the same invite on the provider’s page, with no way to hide it', async () => {
    answers.provider_referral = invites({ ...FREE, canClaim: true });
    const host = await mount(<ReferralCard account="hosted" />);
    const card = host.querySelector<HTMLElement>('section.referral-card')!;
    expect(document.getElementById(card.getAttribute('aria-labelledby')!)?.textContent).toBe(
      'Give usage, get usage',
    );
    expect(card.querySelector('code')?.textContent).toBe(FREE.url);
    expect(card.textContent).toContain('2 of 5 friends joined · 1 pending');
    expect(card.textContent).toContain('Your friend sees your name on the sign-in page.');
    expect(button(card, 'Copy link')).toBeDefined();
    expect(button(card, 'Have an invite code?')).toBeDefined();
    expect(button(card, 'Hide from composer')).toBeUndefined();
  });

  it('shows nothing for an account with no invite', async () => {
    const host = await mount(<ReferralCard account="other" />);
    expect(host.textContent).toBe('');
  });
});
