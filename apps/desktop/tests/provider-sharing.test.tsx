// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { NoticeCards } from '../src/NoticeCards';
import { report } from '../src/report';
import { refreshSharing, setSharing } from '../src/sharingOffers';
import { Settings } from '../src/Settings';
import { defaultConfig, type NeedsYouNotice, type SharingOffer } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/RemoteControlSettings', () => ({ RemoteControlSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));
vi.mock('../src/ThirdPartyLicenses', () => ({ ThirdPartyLicenses: () => null }));

const updates: Updates = {
  status: null,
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
  checksEnded: 0,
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

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

/** A provider's offer, as its service words it, for `account`. */
const offer = (account: string, overrides: Partial<SharingOffer> = {}): SharingOffer => ({
  account,
  name: 'Hosted',
  signIn: 1,
  offered: true,
  enabled: false,
  version: 3,
  revision: 0,
  title: 'Share what you send with Hosted',
  disclosure: 'Hosted keeps what you send to improve its models.',
  policyUrl: 'https://hosted.example/sharing',
  asked: false,
  ...overrides,
});

/** The host's read: `offers`, of `accounts` (by default theirs). */
const listed = (offers: SharingOffer[], accounts = offers.map((shown) => shown.account)) => ({
  accounts,
  offers,
});

/** Answers the host's calls: `offers` to `provider_sharing`, `answers` to the rest by method. */
function host(
  offers: SharingOffer[],
  answers: Record<string, unknown> = {},
  accounts = offers.map((shown) => shown.account),
) {
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'provider_sharing') return listed(offers, accounts);
    if (method in answers) {
      const answer = answers[method];
      if (answer instanceof Promise) return answer;
      if (answer instanceof Error) throw answer;
      return answer;
    }
    return { models: [], errors: [], sounds: [] };
  });
}

const calls = (method: string) =>
  vi
    .mocked(backend)
    .mock.calls.filter(([called]) => called === method)
    .map(([, params]) => params);

const button = (name: string, within: ParentNode = container) =>
  [...within.querySelectorAll<HTMLButtonElement>('button')].find(
    (candidate) => candidate.textContent === name,
  );

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function showPrivacy() {
  await act(async () => {
    root.render(
      <Settings
        config={defaultConfig}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page: 'privacy' }}
        close={vi.fn()}
        fail={vi.fn()}
      />,
    );
  });
  await settle();
}

async function showNotices(notices: NeedsYouNotice[]) {
  await act(async () => {
    root.render(<NoticeCards notices={notices} fail={vi.fn()} />);
  });
  await settle();
}

const group = () =>
  container.querySelector<HTMLElement>('.settings-group[data-group="Shared with providers"]');

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(action).mockResolvedValue(undefined);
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

it('shows nothing under Privacy while no provider offers data sharing', async () => {
  host([]);
  await showPrivacy();
  expect(calls('provider_sharing')).not.toHaveLength(0);
  expect(group()).toBeNull();
  // A host from before data sharing offers none, quietly.
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'provider_sharing')
      throw new Error('Unknown backend operation: provider_sharing');
    return { models: [], errors: [], sounds: [] };
  });
  await showPrivacy();
  expect(group()).toBeNull();
});

it('turns a provider’s data sharing on in its own words, showing the choice at once', async () => {
  let save!: (answer: unknown) => void;
  const saved = new Promise((resolve) => (save = resolve));
  host([offer('settings-on')], { provider_sharing_set: saved });
  await showPrivacy();
  const shared = group()!;
  expect(shared).not.toBeNull();
  expect(shared.querySelector('h4')?.textContent).toBe('Hosted');
  const box = shared.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(box.checked).toBe(false);
  expect(shared.querySelector('label')?.textContent).toBe('Share what you send with Hosted');
  expect(shared.textContent).toContain('Hosted keeps what you send to improve its models.');
  const policy = shared.querySelector<HTMLAnchorElement>('a')!;
  expect(policy.textContent).toBe('hosted.example/sharing');
  await act(async () => policy.click());
  expect(openUrl).toHaveBeenCalledWith('https://hosted.example/sharing');

  await act(async () => box.click());
  // Checked at once, and held while the host saves it.
  expect(box.checked).toBe(true);
  expect(box.disabled).toBe(true);
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'settings-on', signIn: 1, enabled: true, version: 3 },
  ]);
  await act(async () => {
    save({ offer: offer('settings-on', { enabled: true, asked: true }), changed: false });
    await saved;
  });
  const after = group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(after.checked).toBe(true);
  expect(after.disabled).toBe(false);
  expect(group()!.querySelector('[role="status"]')).toBeNull();
});

it('answers naming the state shown, as the provider named it', async () => {
  host([offer('named', { epoch: 'e-7', subject: 'subject-a', email: 'person@example.com' })], {
    provider_sharing_set: {
      offer: offer('named', { enabled: true, asked: true, revision: 1, epoch: 'e-8' }),
      changed: false,
    },
  });
  await showPrivacy();
  expect(group()!.querySelector('h4')?.textContent).toBe('Hosted · person@example.com');
  await act(async () =>
    group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click(),
  );
  await settle();
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'named', signIn: 1, enabled: true, version: 3, epoch: 'e-7', subject: 'subject-a' },
  ]);
});

it('shows words that changed before the choice was saved, to choose again', async () => {
  const changed = offer('settings-changed', { version: 4, title: 'New words from Hosted' });
  host([offer('settings-changed')], {
    provider_sharing_set: { offer: changed, changed: true },
  });
  await showPrivacy();
  await act(async () =>
    group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click(),
  );
  await settle();
  const shared = group()!;
  expect(shared.querySelector('label')?.textContent).toBe('New words from Hosted');
  expect(shared.querySelector<HTMLInputElement>('input[type="checkbox"]')!.checked).toBe(false);
  expect(shared.querySelector('[role="status"]')?.textContent).toContain(
    'changed since it was shown',
  );
});

it('says only that a choice was not saved, reports why, and shows the choice as it stands', async () => {
  host([offer('settings-failed', { enabled: true })], {
    provider_sharing_set: new Error('the host could not reach the provider'),
  });
  await showPrivacy();
  await act(async () =>
    group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click(),
  );
  await settle();
  const shared = group()!;
  expect(shared.querySelector<HTMLInputElement>('input[type="checkbox"]')!.checked).toBe(true);
  expect(shared.querySelector('[role="alert"]')?.textContent).toBe(
    'Your choice was not saved. Try again.',
  );
  expect(shared.textContent).not.toContain('could not reach');
  expect(vi.mocked(report)).toHaveBeenCalledWith(
    new Error('the host could not reach the provider'),
  );
});

it('lets sharing that is on be turned off once the provider no longer offers it', async () => {
  const off = offer('settings-gone', {
    offered: false,
    enabled: true,
    title: '',
    disclosure: '',
    policyUrl: undefined,
    revision: 4,
  });
  const hidden = { ...off, enabled: false, revision: 5 };
  host([off], { provider_sharing_set: { offer: hidden, changed: false } });
  await showPrivacy();
  const box = group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(group()!.querySelector('label')?.textContent).toBe('Share data with Hosted');
  expect(box.checked).toBe(true);
  expect(box.disabled).toBe(false);
  // Turned off, and offered no more: gone.
  await act(async () => box.click());
  await settle();
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'settings-gone', signIn: 1, enabled: false, version: 3 },
  ]);
  expect(group()).toBeNull();
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => (resolve = settle));
  return { promise, resolve };
}

it('keeps the newest state, whatever order a read and a change answer in', async () => {
  let run = 0;
  for (const counted of [true, false])
    for (const readBegins of ['before the change', 'during the change'] as const)
      for (const readSaw of ['the old state', 'the new state'] as const)
        for (const first of ['read', 'change'] as const) {
          const account = `race-${++run}`;
          const scenario = `${counted ? 'counted' : 'uncounted'}, read ${readBegins} saw ${readSaw}, ${first} answers first`;
          // On, then turned off: the service records the change as a newer
          // revision, unless it keeps no count.
          const before = offer(account, { enabled: true, asked: true, revision: counted ? 5 : 0 });
          const after = offer(account, { enabled: false, asked: true, revision: counted ? 6 : 0 });
          await act(async () => root.unmount());
          root = createRoot(container);
          host([before]);
          await showPrivacy();
          const box = () => group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
          expect(box().checked, scenario).toBe(true);

          const read = deferred<unknown>();
          const change = deferred<unknown>();
          let reads = 0;
          vi.mocked(backend).mockImplementation(async (method: string) => {
            if (method === 'provider_sharing')
              // The read under test, then any later one, which sees the change.
              return ++reads === 1 ? read.promise : listed([after]);
            if (method === 'provider_sharing_set') return change.promise;
            return { models: [], errors: [], sounds: [] };
          });
          if (readBegins === 'before the change') void refreshSharing();
          await act(async () => box().click());
          if (readBegins === 'during the change') void refreshSharing();
          // An off click shows off at once, and holds while it is recorded.
          expect(box().checked, scenario).toBe(false);
          expect(box().disabled, scenario).toBe(true);
          const answers = {
            read: () => read.resolve(listed([readSaw === 'the old state' ? before : after])),
            change: () => change.resolve({ offer: after, changed: false }),
          };
          const second = first === 'read' ? 'change' : 'read';
          await act(async () => answers[first]());
          await settle();
          expect(box().checked, `${scenario}: after the ${first}`).toBe(false);
          await act(async () => answers[second]());
          await settle();
          // Confirmed by the state that records it, and never undone by an
          // older one.
          expect(box().checked, `${scenario}: after both`).toBe(false);
          expect(box().disabled, scenario).toBe(false);
        }
});

it('never lets an older change bring back what a newer state hid', async () => {
  host([offer('hidden-newer', { enabled: true, asked: true, revision: 5 })]);
  await showPrivacy();
  const change = deferred<unknown>();
  host([], { provider_sharing_set: change.promise });
  await act(async () =>
    group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click(),
  );
  // Turned off and offered no more, as of a newer revision, before the
  // change answers.
  const gone = offer('hidden-newer', {
    offered: false,
    enabled: false,
    asked: true,
    revision: 7,
    title: '',
  });
  host([gone], { provider_sharing_set: change.promise });
  await act(async () => refreshSharing());
  expect(group()).toBeNull();
  await act(async () => {
    change.resolve({
      offer: offer('hidden-newer', { enabled: false, asked: true, revision: 6 }),
      changed: false,
    });
    await settle();
  });
  expect(group()).toBeNull();
});

it('keeps a confirmed state through a failed read, against an older change that answers late', async () => {
  const shown = offer('failed-read', { enabled: true, asked: true, revision: 5 });
  host([shown]);
  await showPrivacy();
  const box = () => group()?.querySelector<HTMLInputElement>('input[type="checkbox"]');
  // Two changes: the first answers late, the second at once.
  const late = deferred<unknown>();
  vi.mocked(backend).mockImplementationOnce(async () => late.promise);
  const first = setSharing(shown, false);
  host([], {
    provider_sharing_set: {
      offer: offer('failed-read', { enabled: true, asked: true, revision: 7 }),
      changed: false,
    },
  });
  await act(async () => {
    await setSharing(shown, true);
  });
  expect(box()!.checked).toBe(true);
  // A read that fails for the account shows nothing, and forgets nothing.
  host([], {}, ['failed-read']);
  await act(async () => refreshSharing());
  expect(group()).toBeNull();
  await act(async () => {
    late.resolve({
      offer: offer('failed-read', { enabled: false, asked: true, revision: 6 }),
      changed: false,
    });
    await first;
  });
  // The next read, whatever it brings that is older, shows the newest.
  host([offer('failed-read', { enabled: false, asked: true, revision: 6 })]);
  await act(async () => refreshSharing());
  expect(box()!.checked).toBe(true);
});

it('shows a new sign-in its own state, however a read in flight interleaves with it', async () => {
  const read = deferred<unknown>();
  let reads = 0;
  const before = offer('same-slot', { enabled: true, asked: true, revision: 10, signIn: 1 });
  const after = offer('same-slot', { signIn: 3 });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'provider_sharing') return ++reads === 1 ? read.promise : listed([after]);
    if (method === 'provider_sharing_set')
      // A late answer to the earlier sign-in's change.
      return {
        offer: offer('same-slot', { enabled: true, asked: true, revision: 11, signIn: 1 }),
        changed: false,
      };
    return { models: [], errors: [], sounds: [] };
  });
  await showPrivacy();
  // Signed out, then in again, perhaps as someone else, while the read was
  // under way: the two events ask for one more read.
  void refreshSharing();
  void refreshSharing();
  await act(async () => {
    read.resolve(listed([before]));
    await refreshSharing();
  });
  await settle();
  // The new sign-in, which the service never recorded an answer for, shows
  // sharing off, though the earlier one's revision was higher.
  const box = () => group()!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(box().checked).toBe(false);
  // And nothing of the earlier sign-in's comes back.
  await act(async () => {
    await setSharing(before, true);
  });
  expect(box().checked).toBe(false);
});

it('offers each refusal’s fix: the service’s page, its data sharing, or signing in again', async () => {
  host([offer('refused', { asked: true })], {
    provider_sharing_set: {
      offer: offer('refused', { enabled: true, asked: true }),
      changed: false,
    },
  });
  vi.mocked(invoke).mockImplementation(async (command: string) => {
    if (command === 'sign_in_status')
      return {
        signedIn: true,
        ready: true,
        requiresReauth: false,
        email: null,
        plan: null,
        pending: false,
        error: null,
      };
    return null;
  });
  await showNotices([
    {
      id: 'access',
      title: 'Hosted access needed',
      text: 'Not open yet. When you have access, send the thread a message to retry.',
      url: 'https://hosted.example/waitlist',
    },
    {
      id: 'sharing',
      title: 'Hosted data sharing needed',
      text: 'Hosted requires sharing.',
      sharing: 'refused',
    },
    {
      id: 'terms',
      title: 'Hosted terms to accept',
      text: 'Accept the new terms.',
      url: 'https://hosted.example/terms',
      urlLabel: 'Read the terms',
      signIn: 'refused',
    },
  ]);
  const card = (title: string) =>
    container.querySelector<HTMLElement>(`.notice-card[aria-label="${title}"]`)!;

  // The service's page, as a link.
  const page = card('Hosted access needed').querySelector<HTMLAnchorElement>('a')!;
  expect(page.textContent).toBe('hosted.example/waitlist');
  await act(async () => page.click());
  expect(openUrl).toHaveBeenCalledWith('https://hosted.example/waitlist');

  // Data sharing: the provider's own switch, in place.
  const sharing = card('Hosted data sharing needed');
  expect(sharing.querySelector('input')).toBeNull();
  await act(async () => button('Review data sharing', sharing)!.click());
  await settle();
  const box = sharing.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(sharing.querySelector('label')?.textContent).toBe('Share what you send with Hosted');
  expect(box.checked).toBe(false);
  await act(async () => box.click());
  await settle();
  expect(calls('provider_sharing_set')).toEqual([
    { account: 'refused', signIn: 1, enabled: true, version: 3 },
  ]);
  expect(sharing.querySelector<HTMLInputElement>('input[type="checkbox"]')!.checked).toBe(true);

  // Terms: signing in again, out of the session first, and the terms as a link.
  const terms = card('Hosted terms to accept');
  const read = [...terms.querySelectorAll('a')].find(
    (link) => link.textContent === 'Read the terms',
  )!;
  await act(async () => read.click());
  expect(openUrl).toHaveBeenCalledWith('https://hosted.example/terms');
  await act(async () => button('Sign in again', terms)!.click());
  await settle();
  const commands = vi
    .mocked(invoke)
    .mock.calls.map(([command]) => command)
    .filter((command) => command !== 'sign_in_status');
  expect(commands).toEqual(['sign_in_sign_out', 'sign_in_begin']);
  expect(
    vi.mocked(invoke).mock.calls.find(([command]) => command === 'sign_in_begin')?.[1],
  ).toEqual({ account: 'refused' });
});

it('offers Open Providers on a limit notice and runs the callback when clicked', async () => {
  host([]);
  const openProviders = vi.fn();
  await act(async () => {
    root.render(
      <NoticeCards
        notices={[
          {
            id: 'limit',
            title: 'Hosted limit reached',
            text: 'Allowance spent.',
            openProviders: true,
          },
          {
            id: 'other',
            title: 'Hosted access needed',
            text: 'Access needed.',
          },
        ]}
        fail={vi.fn()}
        openProviders={openProviders}
      />,
    );
  });
  await settle();
  const limitCard = container.querySelector<HTMLElement>(
    '.notice-card[aria-label="Hosted limit reached"]',
  )!;
  const otherCard = container.querySelector<HTMLElement>(
    '.notice-card[aria-label="Hosted access needed"]',
  )!;
  expect(button('Open Providers', otherCard)).toBeUndefined();
  const open = button('Open Providers', limitCard)!;
  expect(open).toBeDefined();
  await act(async () => open.click());
  expect(openProviders).toHaveBeenCalledTimes(1);
});
