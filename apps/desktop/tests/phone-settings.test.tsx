// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { backend } from '../src/api';
import { MIGRATION_NOTICE, MOVING, PhoneSettings } from '../src/PhoneSettings';
import {
  DEFAULT_CONNECTIONS,
  type ConnectionsConfig,
  type PairedPhone,
  type PhoneAttempt,
  type PhoneEndpoint,
  type PhoneOfferState,
  type PhoneStatus,
} from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn() }));
vi.mock('../src/clipboard', () => ({ copyText: vi.fn(async () => {}) }));

let container: HTMLDivElement;
let root: Root;
let status: PhoneStatus;
let offer: PhoneOfferState;
let emitPhones: ((status: PhoneStatus) => void) | undefined;
let emitResync: (() => void) | undefined;
const fail = vi.fn();
const setConnection = vi.fn();
const setPhone = vi.fn();

const on: ConnectionsConfig = { phones: true, relays: 'public', listen: 'all', port: 41641 };
const ready: Extract<PhoneEndpoint, { state: 'ready' }> = {
  state: 'ready',
  id: 'b5a2c0ffee',
  port: 41641,
  homeRelay: 'https://relay-b.example./',
  addrs: ['192.168.1.20:41641'],
  missing: [],
  relays: [{ url: 'https://relay-b.example./', state: 'connected' }],
  network: { udpV4: true, udpV6: false, publicV4: '198.51.100.4:41641' },
};
const link =
  'river-pilot://pair?v=2&node=b5a2c0ffee&relay=https%3A%2F%2Frelay-b.example.%2F&lookup=public&addr=192.168.1.20%3A41641&code=c&host=h&name=n';

/** A code still open, with `remaining` seconds left by the daemon's clock. */
const open = (remaining: number): PhoneOfferState => ({
  state: 'open',
  expiresAt: Date.now() + remaining * 1000,
  remaining,
});

const attempt = (id: string, digits: string): PhoneAttempt => ({
  state: 'awaitingApproval',
  attempt: id,
  name: 'Ada’s iPhone',
  platform: 'ios',
  model: 'iPhone 17 Pro',
  os: 'iOS 27.1',
  appVersion: '1.4',
  digits,
  remaining: 300,
});

const direct: PairedPhone = {
  id: 'd1',
  name: 'Ada’s iPhone',
  platform: 'ios',
  pairedAt: '2026-11-23T20:00:00.000Z',
  model: 'iPhone 17 Pro',
  os: 'iOS 27.1',
  appVersion: '1.4',
  connected: true,
  path: 'direct',
  ip: '100.101.102.7',
  ipKind: 'tailscale',
  // A direct path shows the address this computer saw, not the phone's word.
  reportedIp: '198.51.100.23',
  lastActiveAt: '2026-11-30T09:00:00.000Z',
};
const relayed: PairedPhone = {
  id: 'd2',
  name: 'Pixel 10',
  platform: 'android',
  pairedAt: '2026-11-20T20:00:00.000Z',
  model: 'Pixel 10',
  os: 'Android 16',
  appVersion: '1.4',
  connected: false,
  path: 'relayed',
  relay: 'relay-b.example',
  reportedIp: '203.0.113.7',
  lastActiveAt: '2026-11-29T18:30:00.000Z',
};
/** The older wss:// listener, still serving phones paired before. */
const wss: PhoneStatus['listener'] = {
  state: 'listening',
  address: 'mac.tail1234.ts.net',
  port: 8722,
  bound: ['100.101.102.103'],
  private: true,
};
const roaming: PairedPhone = {
  id: 'd6',
  name: 'Travel phone',
  platform: 'android',
  pairedAt: '2026-11-21T20:00:00.000Z',
  model: 'Pixel 9a',
  os: 'Android 16',
  appVersion: '1.4',
  connected: false,
  path: 'direct',
  ip: '198.51.100.40',
  ipKind: 'public',
  lastActiveAt: '2026-11-28T08:00:00.000Z',
};
const older: PairedPhone = {
  id: 'd3',
  name: 'Old iPad',
  platform: 'ios',
  pairedAt: '2026-10-01T20:00:00.000Z',
  connected: false,
  path: 'wss',
  ip: '192.168.1.44',
  ipKind: 'lan',
  lastSeenAt: '2026-11-01T12:00:00.000Z',
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
    this.removeAttribute('open');
  };
  status = {
    connections: on,
    endpoint: ready,
    listener: { state: 'off' },
    notice: null,
    duplicateKey: false,
    phones: [],
  };
  offer = open(600);
  emitPhones = undefined;
  emitResync = undefined;
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    if (event === 'river-pilot-phones')
      emitPhones = (payload) =>
        (handler as (event: { payload: PhoneStatus }) => void)({ payload } as never);
    if (event === 'river-pilot-resync')
      emitResync = () =>
        (handler as (event: { payload: null }) => void)({ payload: null } as never);
    return () => {};
  });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    switch (method) {
      case 'phones':
        return status;
      case 'phone_addresses':
        return {
          addresses: [
            { address: 'ada-mac.tail1234.ts.net', kind: 'magicDns', interface: '', private: true },
            { address: '100.101.102.103', kind: 'tailscale', interface: 'utun4', private: true },
            { address: '192.168.1.20', kind: 'lan', interface: 'en0', private: true },
          ],
        };
      case 'phone_pair':
        return {
          offer: 'offer-1',
          link,
          svg: '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
          text: '',
          expiresAt: Date.now() + 600_000,
        };
      case 'phone_pair_state':
        return offer;
      case 'phone_allow':
        return { device: 'd1', name: 'Ada’s iPhone' };
      default:
        return {};
    }
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  vi.useRealTimers();
  act(() => root.unmount());
  container.remove();
  emitPhones = undefined;
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

async function render(connections: ConnectionsConfig = on, into = root, moved = false) {
  await act(async () =>
    into.render(
      <PhoneSettings
        connections={connections}
        moved={moved}
        phones={undefined}
        setConnection={setConnection}
        setPhone={setPhone}
        fail={fail}
      />,
    ),
  );
}

/** A backend call the test answers when it chooses. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Answers `method` with what `answer` returns, and the rest as before. */
function answering(method: string, answer: (args: unknown) => Promise<unknown>) {
  const before = vi.mocked(backend).getMockImplementation()!;
  vi.mocked(backend).mockImplementation(async (called: string, args: unknown) =>
    called === method ? answer(args) : before(called, args as never),
  );
}

const button = (text: string, within: ParentNode = container) =>
  [...within.querySelectorAll('button')].find((element) => element.textContent === text);
const calls = (method: string) =>
  vi.mocked(backend).mock.calls.filter(([called]) => called === method);
const statusText = () => container.querySelector('[role="status"]')?.textContent;
const sheet = () => container.querySelector('.phone-pairing');
const sheetText = () => sheet()?.querySelector('[role="status"]')?.textContent;
const radio = (label: string) =>
  [...container.querySelectorAll<HTMLLabelElement>('label.phone-choice')]
    .find((element) => element.textContent === label)
    ?.querySelector('input') as HTMLInputElement;
const dialog = () => document.querySelector<HTMLDialogElement>('dialog.phone-confirm[open]');
/** One poll of the code's state: the sheet asks once a second. */
const poll = () => act(async () => vi.advanceTimersByTime(1000));
const fakeTimers = () =>
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });

async function blurWith(input: HTMLInputElement, value: string) {
  await act(async () => {
    input.value = value;
    input.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
  });
}

it('is off by default, contacts no relay, and turns on with one switch', async () => {
  status = { ...status, connections: null, endpoint: { state: 'off' } };
  await render(DEFAULT_CONNECTIONS);
  const allow = container.querySelector<HTMLInputElement>(
    '[data-search="connections.phones"] input',
  )!;
  expect(allow.checked).toBe(false);
  expect(statusText()).toBe('Phones can’t connect to this computer.');
  // The relays picker shows once phones are allowed.
  expect(container.querySelector('[data-search="connections.relays"]')).toBeNull();
  expect(button('Pair a phone')!.disabled).toBe(true);
  await act(async () => allow.click());
  expect(setConnection).toHaveBeenCalledWith('phones', true, expect.any(Function));
});

it('offers public relays, your own relay, or none, and checks your own as https', async () => {
  await render();
  expect(radio('Public relays (n0.computer)').checked).toBe(true);
  expect(radio('Your own relay…').checked).toBe(false);
  expect(radio('None: same network or VPN only').checked).toBe(false);

  await act(async () => radio('None: same network or VPN only').click());
  expect(setConnection).toHaveBeenLastCalledWith('relays', 'none', expect.any(Function));

  setConnection.mockClear();
  await act(async () => radio('Your own relay…').click());
  // Chosen, but nothing saves until a URL does.
  expect(setConnection).not.toHaveBeenCalled();
  const url = container.querySelector<HTMLInputElement>('input[aria-label="Relay URL"]')!;
  await blurWith(url, 'http://relay.example.com');
  expect(container.querySelector('#phone-relay-error')?.textContent).toMatch(/https/);
  expect(url.getAttribute('aria-invalid')).toBe('true');
  expect(setConnection).not.toHaveBeenCalled();
  await blurWith(url, 'not a url');
  expect(container.querySelector('#phone-relay-error')?.textContent).toMatch(/isn’t a URL/);
  await blurWith(url, 'https://relay.example.com, https://relay.example.com/');
  expect(container.querySelector('#phone-relay-error')?.textContent).toMatch(/twice/);
  expect(setConnection).not.toHaveBeenCalled();
  await blurWith(url, 'https://relay.example.com');
  expect(container.querySelector('#phone-relay-error')).toBeNull();
  expect(setConnection).toHaveBeenLastCalledWith(
    'relays',
    ['https://relay.example.com'],
    expect.any(Function),
  );

  // Saved, the daemon writes it back with a slash: the same relay, not saved again.
  setConnection.mockClear();
  await render({ ...on, relays: ['https://relay.example.com/'] });
  expect(radio('Your own relay…').checked).toBe(true);
  const saved = container.querySelector<HTMLInputElement>('input[aria-label="Relay URL"]')!;
  expect(saved.value).toBe('https://relay.example.com/');
  await blurWith(saved, 'https://relay.example.com');
  expect(setConnection).not.toHaveBeenCalled();
  await act(async () => radio('Public relays (n0.computer)').click());
  expect(setConnection).toHaveBeenLastCalledWith('relays', 'public', expect.any(Function));
});

it('says when phones can reach this computer from anywhere, directly only, or why not', async () => {
  await render();
  expect(statusText()).toBe('Ready: phones can reach this computer from anywhere.');
  expect(button('Pair a phone')!.disabled).toBe(false);

  await act(async () =>
    emitPhones!({
      ...status,
      endpoint: {
        ...ready,
        homeRelay: null,
        relays: [{ url: ready.homeRelay!, state: 'unreachable', error: 'connection refused' }],
      },
    }),
  );
  expect(statusText()).toBe(
    'Can’t reach the relay relay-b.example: connection refused. Phones on the same network or a VPN can connect.',
  );
  await act(async () =>
    emitPhones!({ ...status, endpoint: { ...ready, network: { udpV4: false, udpV6: false } } }),
  );
  expect(statusText()).toBe(
    'Ready: phones can reach this computer from anywhere, through the relay. No UDP: this network blocks it, so phones can’t connect directly.',
  );

  const none = { ...on, relays: 'none' as const };
  await render(none);
  await act(async () =>
    emitPhones!({
      ...status,
      connections: none,
      endpoint: { ...ready, homeRelay: null, relays: [], network: null },
    }),
  );
  expect(statusText()).toBe('Ready: direct only. Phones on the same network or a VPN can connect.');

  await render(on);
  await act(async () =>
    emitPhones!({
      ...status,
      endpoint: { state: 'failed', port: 41641, error: 'Address in use', portInUse: true },
    }),
  );
  expect(statusText()).toBe(
    'Not ready: UDP port 41641 is in use by another program. Choose another port under Advanced.',
  );
  // Said beside the port too, which stays as it was.
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'UDP port 41641 is in use by another program',
  );
  expect(container.querySelector<HTMLInputElement>('input[aria-label="UDP port"]')!.value).toBe(
    '41641',
  );
  expect(button('Pair a phone')!.disabled).toBe(true);
  expect(setConnection.mock.calls.filter(([key]) => key === 'port')).toEqual([]);

  await act(async () =>
    emitPhones!({ ...status, endpoint: { ...ready, missing: ['[::]:41641'] } }),
  );
  expect(container.textContent).toContain(
    'Couldn’t listen on [::]:41641: another program may hold UDP port 41641 there.',
  );
});

it('offers no code for settings the daemon has not applied, and says it is applying them', async () => {
  await render({ ...on, relays: 'none' });
  expect(statusText()).toBe('Applying…');
  expect(button('Pair a phone')!.disabled).toBe(true);
  // Turning phones off reads as done only once the endpoint stops.
  await render({ ...on, phones: false });
  expect(statusText()).toBe(
    'Stopping… phones can still connect until this computer stops listening.',
  );
  await act(async () =>
    emitPhones!({ ...status, connections: { ...on, phones: false }, endpoint: { state: 'off' } }),
  );
  expect(statusText()).toBe('Phones can’t connect to this computer.');
});

it('says once that a migrated computer now uses public relays, and how to turn them off', async () => {
  status = { ...status, notice: 'relays' };
  await render();
  const note = container.querySelector('.phone-notice')!;
  expect(note.textContent).toContain(MIGRATION_NOTICE);
  expect(MIGRATION_NOTICE).toBe(
    'Phones now connect with Iroh, and can reach this computer from anywhere through n0.computer’s public relays. The relays see addresses and timing, never content.',
  );
  expect(note.textContent).toContain(
    'To turn the relays off, choose “None: same network or VPN only”',
  );
  await act(async () => button('OK', note)!.click());
  expect(container.querySelector('.phone-notice')).toBeNull();
  expect(calls('phone_notice_dismiss')).toHaveLength(1);

  // Choosing other relays is seeing it too.
  act(() => root.unmount());
  root = createRoot(container);
  await render();
  expect(container.querySelector('.phone-notice')).toBeTruthy();
  await act(async () => radio('None: same network or VPN only').click());
  expect(calls('phone_notice_dismiss')).toHaveLength(2);
  expect(container.querySelector('.phone-notice')).toBeNull();

  // Not while the relays are other than public: there is nothing to say.
  act(() => root.unmount());
  root = createRoot(container);
  await render({ ...on, relays: 'none' });
  expect(container.querySelector('.phone-notice')).toBeNull();

  // Once the daemon's marker is gone, it never shows again.
  act(() => root.unmount());
  root = createRoot(container);
  status = { ...status, notice: null };
  await render();
  expect(container.querySelector('.phone-notice')).toBeNull();
});

it('shows a version 2 code that works once, for 10 minutes, counting down by the daemon’s clock', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  const qr = container.querySelector<HTMLImageElement>('.phone-pairing img')!;
  expect(qr.src).toMatch(/^data:image\/svg\+xml;utf8,/);
  const shown = container.querySelector<HTMLInputElement>('input[aria-label="Pairing link"]')!;
  expect(shown.value).toBe(link);
  expect(shown.value).toMatch(/^river-pilot:\/\/pair\?v=2&node=/);
  expect(sheet()!.textContent).toContain('Works once, for 10 minutes');
  // Asked as it opens: the daemon says what is left.
  expect(calls('phone_pair_state')).toEqual([['phone_pair_state', { offer: 'offer-1' }]]);
  expect(sheet()!.textContent).toContain('(10:00 left)');
  offer = open(599);
  await poll();
  expect(sheet()!.textContent).toContain('(9:59 left)');
  expect(calls('phone_pair_state')).toHaveLength(2);
});

it('cancels the code when Cancel is clicked with it up, and one that arrives after the sheet closed', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
  await act(async () => button('Cancel')!.click());
  expect(sheet()).toBeNull();
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);

  // Closed while the code was made: it never shows, and is cancelled as it comes.
  const made = deferred<unknown>();
  answering('phone_pair', () => made.promise);
  await act(async () => button('Pair a phone')!.click());
  await act(async () => button('Cancel')!.click());
  await act(async () =>
    made.resolve({ offer: 'offer-2', link, svg: '<svg/>', text: '', expiresAt: 0 }),
  );
  expect(sheet()).toBeNull();
  expect(container.innerHTML).not.toContain('code=c');
  expect(calls('phone_pair_cancel').at(-1)).toEqual(['phone_pair_cancel', { offer: 'offer-2' }]);
});

it('cancels the open code when the window goes away', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  await act(async () => window.dispatchEvent(new Event('pagehide')));
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);
  // Once: Settings closing after it cancels nothing more.
  act(() => root.unmount());
  expect(calls('phone_pair_cancel')).toHaveLength(1);
  root = createRoot(container);
});

it('asks to Allow the phone that presented the code, and pairs exactly that attempt', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  expect(sheetText()).toBe(
    'A phone that calls itself “Ada’s iPhone” (iPhone 17 Pro) wants to connect. Allow it only if you just scanned this code, and it shows 418 207.',
  );
  // The digits sit in their own place, first in the prompt.
  const approval = sheet()!.querySelector('.phone-approval')!;
  expect(approval.firstElementChild?.className).toBe('phone-digits');
  expect(approval.firstElementChild?.textContent).toBe('418 207');
  // The code was presented: its secret is gone.
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.querySelector('.phone-pairing img')).toBeNull();
  expect(container.innerHTML).not.toContain('code=c');
  expect([...approval.querySelectorAll('button')].map((b) => b.textContent)).toEqual([
    'Deny',
    'Allow',
  ]);

  await act(async () => button('Allow')!.click());
  expect(calls('phone_allow')).toEqual([['phone_allow', { attempt: 'a1' }]]);
  expect(sheetText()).toBe('Paired with Ada’s iPhone.');
  await act(async () => button('Done')!.click());
  expect(sheet()).toBeNull();
  // A code that paired is spent: closing cancels nothing.
  expect(calls('phone_pair_cancel')).toEqual([]);
});

it('keeps the name as the daemon cleaned it, and the digits in place however long it is', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  const name = `Ada’s ${'very '.repeat(100)}long iPhone`;
  offer = { ...attempt('a1', '000042'), name, model: '' };
  await poll();
  expect(sheetText()).toContain(`“${name}” (iPhone)`);
  expect(sheet()!.querySelector('.phone-approval')!.firstElementChild?.textContent).toBe('000 042');
});

it('isolates a right-to-left name and model, so they cannot reorder the prompt', async () => {
  fakeTimers();
  status = { ...status, phones: [{ ...direct, name: 'הטלפון של עדה', model: 'גלקסי' }] };
  await render();
  const row = container.querySelector('[data-phone="d1"]')!;
  expect(row.querySelector('strong > bdi')?.textContent).toBe('הטלפון של עדה');
  expect(row.querySelector('dd > bdi')?.textContent).toBe('גלקסי · iOS 27.1 · River Pilot 1.4');
  await act(async () => button('Pair a phone')!.click());
  offer = { ...attempt('a1', '418207'), name: 'הטלפון של עדה', model: 'גלקסי' };
  await poll();
  const isolated = [...sheet()!.querySelectorAll('.phone-ask bdi')].map((bdi) => bdi.textContent);
  expect(isolated).toEqual(['הטלפון של עדה', 'גלקסי']);
  // The digits stay outside any isolate, at the sentence's end.
  expect(sheetText()).toMatch(/it shows 418 207\.$/);
  offer = { state: 'cancelled' };
  await poll();
  expect(sheet()!.querySelector('.phone-outcome bdi')?.textContent).toBe('הטלפון של עדה');
});

it('updates the digits when the phone reconnects, and a stale Allow does nothing', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  const allowed = deferred<unknown>();
  answering('phone_allow', () => allowed.promise);
  await act(async () => button('Allow')!.click());
  expect(button('Allowing…')!.disabled).toBe(true);

  // The phone locked and dialled again: a new attempt, new digits.
  offer = attempt('a2', '903115');
  await poll();
  expect(sheetText()).toContain('it shows 903 115.');
  expect(sheet()!.textContent).toContain('The phone reconnected, so its digits changed.');
  expect(button('Allow')!.disabled).toBe(false);

  // The click on the old prompt answers: it named a1, which no longer waits.
  await act(async () =>
    allowed.reject(new Error('That phone is no longer waiting; this prompt is out of date')),
  );
  expect(fail).not.toHaveBeenCalled();
  expect(sheetText()).toContain('it shows 903 115.');
  expect(calls('phone_allow')).toEqual([['phone_allow', { attempt: 'a1' }]]);

  answering('phone_allow', async () => ({ device: 'd1', name: 'Ada’s iPhone' }));
  await act(async () => button('Allow')!.click());
  expect(calls('phone_allow').at(-1)).toEqual(['phone_allow', { attempt: 'a2' }]);
  expect(sheetText()).toBe('Paired with Ada’s iPhone.');
});

it('says the daemon’s own words when an Allow failed and closed the code', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  answering('phone_allow', async () => {
    // As the daemon does: a pairing that failed closes the code.
    offer = { state: 'closed' };
    throw new Error('database is locked');
  });
  await act(async () => button('Allow')!.click());
  expect(sheetText()).toBe(
    'Couldn’t pair the phone: database is locked. Make a new code to try again.',
  );
  expect(button('New code')).toBeTruthy();
});

it('says the daemon’s own words when a Deny failed and closed the code', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  answering('phone_deny', async () => {
    offer = { state: 'closed' };
    throw new Error('the store is read-only');
  });
  await act(async () => button('Deny')!.click());
  expect(sheetText()).toBe(
    'Couldn’t answer the phone: the store is read-only. Make a new code to try again.',
  );
});

it('reports an Allow that never reached the daemon, and keeps asking', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  const broken = new Error('the link to the host dropped');
  answering('phone_allow', async () => {
    throw broken;
  });
  await act(async () => button('Allow')!.click());
  expect(fail).toHaveBeenCalledWith(broken);
  expect(sheetText()).toContain('it shows 418 207.');
  expect(button('Allow')!.disabled).toBe(false);
});

it('denies the phone with Deny, and refuses it when the sheet closes', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  await act(async () => button('Deny')!.click());
  expect(calls('phone_deny')).toEqual([['phone_deny', { attempt: 'a1' }]]);
  expect(sheetText()).toBe('Denied. The phone was refused, and this code no longer works.');
  await act(async () => button('Close')!.click());
  expect(calls('phone_pair_cancel')).toEqual([]);

  // Settings closing while a phone waits: its code is cancelled, which refuses it.
  offer = open(600);
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a2', '111222');
  await poll();
  expect(sheetText()).toContain('111 222');
  act(() => root.unmount());
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);
  root = createRoot(container);
});

it('says a code two phones used may have been seen by someone else', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  offer = { state: 'leaked' };
  await poll();
  expect(sheetText()).toBe(
    'Two phones used this code. It may have been seen by someone else. Make a new code.',
  );
  expect(button('Allow')).toBeUndefined();
  expect(calls('phone_allow')).toEqual([]);
  offer = open(600);
  await act(async () => button('New code')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
});

it('says the phone cancelled, by its name, and never as an expiry', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  offer = { state: 'cancelled' };
  await poll();
  expect(sheetText()).toBe('Ada’s iPhone cancelled. Make a new code to pair it.');
  expect(sheetText()).not.toMatch(/expire/i);

  // Cancelled before the sheet saw who it was.
  offer = open(600);
  await act(async () => button('New code')!.click());
  offer = { state: 'cancelled' };
  await poll();
  expect(sheetText()).toBe('The phone cancelled. Make a new code to pair it.');
});

it('says a code expired as the daemon says, and an Allow after it expired pairs nothing', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = { state: 'expired' };
  await poll();
  expect(sheetText()).toBe('This code expired. Make a new code.');

  offer = open(600);
  await act(async () => button('New code')!.click());
  offer = attempt('a1', '418207');
  await poll();
  // Ten minutes pass with the phone waiting: the prompt stays, and the
  // window cancels nothing; the daemon decides at the click.
  await act(async () => vi.advanceTimersByTime(600_000));
  expect(sheetText()).toContain('it shows 418 207.');
  expect(calls('phone_pair_cancel')).toEqual([]);
  answering('phone_allow', async () => {
    offer = { state: 'expired' };
    throw new Error('The code expired before Allow; make a new one and scan it again');
  });
  await act(async () => button('Allow')!.click());
  expect(sheetText()).toBe('This code expired. Make a new code.');
  expect(fail).not.toHaveBeenCalled();
});

it('drops the code when the daemon says its time is up, and asks at once how it ended', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  const answers = [open(0), { state: 'expired' } as PhoneOfferState];
  answering('phone_pair_state', async () => answers.shift() ?? { state: 'expired' });
  await poll();
  // Off the screen, and asked again at once, not a second later.
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.innerHTML).not.toContain('code=c');
  expect(sheetText()).toBe('This code expired. Make a new code.');
  expect(calls('phone_pair_state')).toHaveLength(3);
  // The daemon expired it: the window cancels nothing.
  expect(calls('phone_pair_cancel')).toEqual([]);
});

it('takes the code off the screen as its time is up, while the daemon has still to say how it ended', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  let asked = 0;
  answering('phone_pair_state', () =>
    // Time up, then the follow-up stalls.
    asked++ === 0 ? Promise.resolve(open(0)) : new Promise(() => {}),
  );
  await poll();
  expect(asked).toBe(2);
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.querySelector('.phone-pairing img')).toBeNull();
  expect(container.innerHTML).not.toContain('code=c');
  expect(sheetText()).toBe('This code’s 10 minutes are up…');
});

it('shows a phone that presents the code in the last poll before its time is up', async () => {
  fakeTimers();
  await render();
  await act(async () => button('Pair a phone')!.click());
  const answers: PhoneOfferState[] = [open(0), attempt('a1', '418207')];
  answering('phone_pair_state', async () => answers.shift() ?? attempt('a1', '418207'));
  await poll();
  // Shown and asked about, never refused at a deadline of the window's own.
  expect(sheetText()).toContain('it shows 418 207.');
  expect(calls('phone_pair_cancel')).toEqual([]);
  // The daemon keeps asking at the poll's pace, no faster.
  expect(vi.getTimerCount()).toBe(1);
  await act(async () => button('Allow')!.click());
  expect(calls('phone_allow')).toEqual([['phone_allow', { attempt: 'a1' }]]);
});

it('takes nothing from the window’s clock: a skewed expiry changes nothing', async () => {
  fakeTimers();
  // The daemon's clock is an hour behind this window's: its expiry reads as past.
  answering('phone_pair', async () => ({
    offer: 'offer-1',
    link,
    svg: '<svg/>',
    text: '',
    expiresAt: Date.now() - 3_600_000,
  }));
  answering('phone_pair_state', async () => ({
    state: 'open',
    expiresAt: Date.now() - 3_600_000,
    remaining: 600,
  }));
  await render();
  await act(async () => button('Pair a phone')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
  expect(sheet()!.textContent).toContain('(10:00 left)');
  // Ten minutes by this window's clock: the daemon still says ten are left.
  await act(async () => vi.advanceTimersByTime(600_000));
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
  expect(sheet()!.textContent).not.toMatch(/expired/);
  expect(calls('phone_pair_cancel')).toEqual([]);
});

it('shows every other ending: a newer code, phones off, or a revoke', async () => {
  fakeTimers();
  await render();
  for (const [state, text] of [
    ['replaced', 'A newer code replaced this one.'],
    ['denied', 'Denied. The phone was refused, and this code no longer works.'],
    ['closed', 'This code no longer works. Make a new code.'],
  ] as const) {
    offer = open(600);
    await act(async () => (button('New code') ?? button('Pair a phone'))!.click());
    offer = { state };
    await poll();
    expect(sheetText(), state).toBe(text);
  }
});

it('asks for Allow only in the window that opened the code', async () => {
  fakeTimers();
  // Another window on the same host, which opened no code.
  const other = document.createElement('div');
  document.body.append(other);
  const elsewhere = createRoot(other);
  await render(on, elsewhere);
  await render();
  await act(async () => button('Pair a phone')!.click());
  offer = attempt('a1', '418207');
  await poll();
  expect(sheetText()).toContain('418 207');
  expect(other.querySelector('.phone-pairing')).toBeNull();
  expect(other.textContent).not.toContain('418');
  // Every call about the code goes to this window's own host.
  expect(
    calls('phone_pair_state').every(([, args]) => (args as { offer: string }).offer === 'offer-1'),
  ).toBe(true);
  act(() => elsewhere.unmount());
  other.remove();
});

it('lists each phone: name, type, connection, address, last active, paired', async () => {
  status = { ...status, phones: [direct, relayed, older, roaming] };
  await render();
  const rows = [...container.querySelectorAll('[aria-label="Paired phones"] > li')];
  expect(rows.map((row) => row.querySelector('strong')?.textContent)).toEqual([
    'Ada’s iPhone',
    'Pixel 10',
    'Old iPad',
    'Travel phone',
  ]);
  const facts = (row: Element) =>
    Object.fromEntries(
      [...row.querySelectorAll('dt')].map((dt) => [
        dt.textContent,
        dt.nextElementSibling?.textContent,
      ]),
    );
  expect(facts(rows[0])).toMatchObject({
    Type: 'iPhone 17 Pro · iOS 27.1 · River Pilot 1.4',
    Connection: 'Iroh, direct',
    IP: '100.101.102.7 · Tailscale',
    'Last active': 'Connected now',
  });
  expect(facts(rows[0]).Paired).toMatch(/2026/);
  expect(facts(rows[1])).toMatchObject({
    Type: 'Pixel 10 · Android 16 · River Pilot 1.4',
    Connection: 'Iroh, relayed',
    IP: 'Relayed via relay-b.example · 203.0.113.7 (reported by the phone)',
  });
  expect(facts(rows[1])['Last active']).toMatch(/2026/);
  expect(facts(rows[2])).toMatchObject({
    Type: 'Older River Pilot app',
    Connection: 'Older app (wss://)',
    IP: '192.168.1.44 · local network',
  });
  expect(facts(rows[2])['Last active']).toMatch(/2026/);
  expect(facts(rows[3])).toMatchObject({
    Connection: 'Iroh, direct',
    IP: '198.51.100.40 · internet',
  });
});

it('marks a phone’s reported address “reported by the phone” wherever it shows', async () => {
  // A phone whose last connection the list has no path for: only its own report.
  const unknown: PairedPhone = {
    ...relayed,
    id: 'd5',
    path: undefined,
    relay: undefined,
    reportedIp: '192.0.2.77',
  };
  status = {
    ...status,
    phones: [direct, relayed, { ...relayed, id: 'd4', relay: undefined }, unknown],
  };
  await render();
  const html = container.innerHTML;
  for (const reported of ['203.0.113.7', '198.51.100.23']) {
    const shown = [...container.querySelectorAll('*')].filter((element) =>
      [...element.childNodes].some(
        (node) => node.nodeType === Node.TEXT_NODE && node.textContent?.includes(reported),
      ),
    );
    for (const element of shown)
      expect(element.closest('.phone-reported')?.textContent, reported).toBe(
        `${reported} (reported by the phone)`,
      );
    // Nowhere else, an attribute or a tooltip included.
    const outside = html.split(reported).length - 1;
    expect(outside, reported).toBe(shown.length);
  }
  // A report beside a direct path, or with no path, is not shown at all.
  expect(html).not.toContain('198.51.100.23');
  expect(html).not.toContain('192.0.2.77');
  expect(container.querySelectorAll('.phone-reported')).toHaveLength(2);
});

it('revokes one phone only after saying only it goes and no key changes', async () => {
  status = { ...status, phones: [direct, relayed] };
  await render();
  const row = container.querySelector('[data-phone="d2"]')!;
  await act(async () => button('Revoke', row)!.click());
  const confirm = dialog()!;
  expect(confirm.textContent).toContain('Revoke Pixel 10?');
  expect(confirm.textContent).toContain('Only this phone is removed.');
  expect(confirm.textContent).toContain('No key changes, and your other phones stay connected.');
  await act(async () => button('Cancel', confirm)!.click());
  expect(dialog()).toBeNull();
  expect(calls('phone_revoke')).toEqual([]);

  const broken = new Error('daemon unreachable');
  answering('phone_revoke', async () => {
    throw broken;
  });
  await act(async () => button('Revoke', row)!.click());
  await act(async () => button('Revoke', dialog()!)!.click());
  // Said in the dialog, which stays open.
  expect(dialog()!.querySelector('[role="alert"]')?.textContent).toBe('daemon unreachable');
  answering('phone_revoke', async () => ({}));
  await act(async () => button('Revoke', dialog()!)!.click());
  expect(calls('phone_revoke').at(-1)).toEqual(['phone_revoke', { id: 'd2' }]);
  expect(dialog()).toBeNull();
});

it('renames a phone in place, and says why one did not save', async () => {
  status = { ...status, phones: [direct] };
  await render();
  const row = () => container.querySelector('[data-phone="d1"]')!;
  await act(async () => button('Rename', row())!.click());
  const field = row().querySelector<HTMLInputElement>(
    'input[aria-label="New name for Ada’s iPhone"]',
  )!;
  expect(field.value).toBe('Ada’s iPhone');
  const broken = new Error('No phone with id d1 is paired with this River Pilot');
  answering('phone_rename', async () => {
    throw broken;
  });
  field.value = 'Work phone';
  await act(async () => button('Save', row())!.click());
  expect(calls('phone_rename')).toEqual([['phone_rename', { id: 'd1', name: 'Work phone' }]]);
  expect(row().querySelector('[role="alert"]')?.textContent).toContain(broken.message);
  answering('phone_rename', async () => ({ name: 'Work phone' }));
  await act(async () => button('Save', row())!.click());
  expect(row().querySelector('input')).toBeNull();

  // Escape leaves it as it was.
  await act(async () => button('Rename', row())!.click());
  await act(async () =>
    row()
      .querySelector('input')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
  );
  expect(row().querySelector('input')).toBeNull();
  expect(calls('phone_rename')).toHaveLength(2);
});

it('unpairs every phone after a confirm that says the key stays', async () => {
  status = { ...status, phones: [direct, relayed] };
  await render();
  await act(async () => button('Unpair every phone…')!.click());
  expect(dialog()!.textContent).toContain('This computer’s connection key stays the same.');
  expect(calls('phone_unpair_all')).toEqual([]);
  await act(async () => button('Unpair every phone', dialog()!)!.click());
  expect(calls('phone_unpair_all')).toEqual([['phone_unpair_all', {}]]);
  expect(calls('phone_reset')).toEqual([]);
});

it('resets the connection key only after saying what it is for, and not for a lost phone', async () => {
  await render();
  await act(async () => button('Reset connection key…')!.click());
  const text = dialog()!.textContent;
  expect(text).toContain('Only for a suspected theft of this computer’s key file.');
  expect(text).toContain('unpairs every phone');
  expect(text).toContain(
    'You never need this for a lost or stolen phone: revoke that phone instead.',
  );
  expect(calls('phone_reset')).toEqual([]);
  await act(async () => button('Reset connection key', dialog()!)!.click());
  expect(calls('phone_reset')).toEqual([['phone_reset', {}]]);
});

it('clamps untrusted phone strings in the Allow prompt so Deny and Allow stay reachable', async () => {
  fakeTimers();
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/settings.css`, 'utf8');
  document.head.append(style);
  try {
    await render();
    await act(async () => button('Pair a phone')!.click());
    const hugeName = 'A'.repeat(100_000);
    const hugeModel = 'M'.repeat(100_000);
    offer = { ...attempt('a1', '418207'), name: hugeName, model: hugeModel };
    await poll();
    const approval = container.querySelector<HTMLElement>('.phone-approval')!;
    const ask = container.querySelector<HTMLElement>('.phone-ask')!;
    const approvalStyle = getComputedStyle(approval);
    expect(approvalStyle.maxWidth).toBe('100%');
    expect(['0', '0px']).toContain(approvalStyle.minWidth);
    const askStyle = getComputedStyle(ask);
    expect(askStyle.maxWidth).toBe('100%');
    expect(askStyle.maxHeight).toBe('8em');
    expect(askStyle.overflow).toBe('auto');
    expect(askStyle.overflowWrap).toBe('anywhere');
    expect(container.querySelector('.phone-digits')?.textContent).toBe('418 207');
    expect(button('Deny', approval)?.disabled).toBe(false);
    expect(button('Allow', approval)?.disabled).toBe(false);
    // An unauthenticated phone cancelling with a huge name is clamped too.
    offer = { state: 'cancelled' };
    await poll();
    const outcome = container.querySelector<HTMLElement>('.phone-outcome')!;
    expect(outcome.textContent).toContain('cancelled. Make a new code to pair it.');
    const outcomeStyle = getComputedStyle(outcome);
    expect(outcomeStyle.maxWidth).toBe('100%');
    expect(outcomeStyle.maxHeight).toBe('8em');
    expect(outcomeStyle.overflow).toBe('auto');
    expect(outcomeStyle.overflowWrap).toBe('anywhere');
  } finally {
    style.remove();
  }
});

it('warns live when another computer uses this computer’s key, and clears after reset', async () => {
  status = { ...status, duplicateKey: false };
  await render();
  expect(container.querySelector('.phone-warning[role="alert"]')).toBeNull();
  // Live river-pilot-phones event raises the warning without reopening Settings.
  await act(async () => emitPhones!({ ...status, duplicateKey: true }));
  const alert = container.querySelector('.phone-warning[role="alert"]')!;
  expect(alert.textContent).toContain('Another computer is using this computer’s connection key.');
  // Turning phones off does not hide the sticky duplicate-key warning.
  await render({ ...on, phones: false });
  expect(container.querySelector('.phone-warning[role="alert"]')?.textContent).toContain(
    'Another computer is using this computer’s connection key.',
  );
  await act(async () =>
    button(
      'Reset connection key…',
      container.querySelector('.phone-warning[role="alert"]')!,
    )!.click(),
  );
  expect(dialog()!.textContent).toContain('Reset connection key?');
  await act(async () => button('Reset connection key', dialog()!)!.click());
  expect(calls('phone_reset')).toEqual([['phone_reset', {}]]);
  // Once the daemon clears the flag on reset and emits river-pilot-phones, the warning clears.
  await act(async () => emitPhones!({ ...status, duplicateKey: false }));
  expect(container.querySelector('.phone-warning[role="alert"]')).toBeNull();
});

it('sets lookup: automatic, n0’s, none or your own, and warns of several relays without it', async () => {
  await render({ ...on, lookup: 'public' });
  const select = container.querySelector<HTMLSelectElement>('select[aria-label="Lookup"]')!;
  expect(select.value).toBe('public');
  const choose = (value: string) =>
    act(async () => {
      select.value = value;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  await choose('auto');
  expect(setConnection).toHaveBeenLastCalledWith('lookup', null, expect.any(Function));
  await choose('none');
  expect(setConnection).toHaveBeenLastCalledWith('lookup', 'none', expect.any(Function));
  setConnection.mockClear();
  await choose('custom');
  expect(setConnection).not.toHaveBeenCalled();
  const url = container.querySelector<HTMLInputElement>('input[aria-label="Lookup server URL"]')!;
  await blurWith(url, 'http://dns.example.com/pkarr');
  expect(setConnection).not.toHaveBeenCalled();
  await blurWith(url, 'https://dns.example.com/pkarr');
  expect(setConnection).toHaveBeenLastCalledWith(
    'lookup',
    'https://dns.example.com/pkarr',
    expect.any(Function),
  );

  const several = { ...on, relays: ['https://a.example.com/', 'https://b.example.com/'] };
  await render(several);
  expect(container.textContent).toContain('With more than one relay and no lookup');
  await render({ ...several, lookup: 'https://dns.example.com/pkarr' });
  expect(container.textContent).not.toContain('With more than one relay and no lookup');
});

it('listens everywhere or only on chosen addresses, never on none', async () => {
  await render();
  await act(async () => radio('Only these addresses').click());
  // A name is never offered: the endpoint listens on addresses.
  expect(setConnection).toHaveBeenLastCalledWith(
    'listen',
    ['100.101.102.103'],
    expect.any(Function),
  );
  await render({ ...on, listen: ['100.101.102.103'] });
  const boxes = [
    ...container.querySelectorAll<HTMLInputElement>(
      '[aria-label="Addresses phones connect to"] input',
    ),
  ];
  expect(boxes.map((box) => box.parentElement?.textContent)).toEqual([
    '100.101.102.103 — Tailscale (utun4)',
    '192.168.1.20 — Local network (en0)',
  ]);
  expect(boxes[0].disabled).toBe(true);
  await act(async () => boxes[1].click());
  expect(setConnection).toHaveBeenLastCalledWith(
    'listen',
    ['100.101.102.103', '192.168.1.20'],
    expect.any(Function),
  );
  await act(async () => radio('Every network interface').click());
  expect(setConnection).toHaveBeenLastCalledWith('listen', 'all', expect.any(Function));
});

it('shows this computer’s connection id and its public address under Advanced', async () => {
  await render();
  const advanced = [...container.querySelectorAll('details')].find(
    (element) => element.querySelector('summary')?.textContent === 'Advanced',
  )!;
  expect(advanced.textContent).toContain('This computer’s connection id: b5a2c0ffee.');
  expect(advanced.textContent).toContain(
    'Its public address, as iroh’s network check saw it: 198.51.100.4:41641.',
  );
  // No mapped address is claimed: iroh does not report the router's answer.
  expect(container.textContent).not.toMatch(/mapped (address|port)|mapped to/i);
});

it('keeps the port the first start picked, and changes it only when asked', async () => {
  await render({ ...on, port: 0 });
  const port = container.querySelector<HTMLInputElement>('input[aria-label="UDP port"]')!;
  expect(port.value).toBe('41641');
  await blurWith(port, '41641');
  expect(setConnection).not.toHaveBeenCalled();
  await blurWith(port, '70000');
  expect(setConnection).not.toHaveBeenCalled();
  await blurWith(port, '41642');
  expect(setConnection).toHaveBeenLastCalledWith('port', 41642, expect.any(Function));
});

it('offers only the switch while the daemon still moves phones from wss://', async () => {
  status = {
    ...status,
    connections: null,
    endpoint: { state: 'off' },
    listener: wss,
    phones: [older],
  };
  await act(async () =>
    root.render(
      <PhoneSettings
        connections={DEFAULT_CONNECTIONS}
        moving="mac.tail1234.ts.net"
        phones={{ enabled: true, address: 'mac.tail1234.ts.net', port: 8722 }}
        setConnection={setConnection}
        setPhone={setPhone}
        fail={fail}
      />,
    ),
  );
  expect(statusText()).toBe(MOVING);
  expect(MOVING).toBe('Moving phones to the new connection; phones on the older app keep working.');
  expect(container.textContent).toContain(
    'Phones on an older River Pilot app still connect at mac.tail1234.ts.net, port 8722',
  );
  // No relays, no pairing, nothing under Advanced, until the move is done.
  expect(container.querySelector('[data-search="connections.relays"]')).toBeNull();
  expect(button('Pair a phone')).toBeUndefined();
  // The older path listens, so its name was found: no choice of where to connect.
  expect(button('Move phones now')).toBeUndefined();
  expect(container.querySelector('details')).toBeNull();
  // Its phones are still listed, each revocable.
  expect(container.querySelector('[data-phone="d3"]')).toBeTruthy();
  // The switch goes to phones.toml, as it did, never to connections.toml.
  const allow = container.querySelector<HTMLInputElement>(
    '[data-search="connections.phones"] input',
  )!;
  expect(allow.checked).toBe(true);
  await act(async () => allow.click());
  expect(setPhone).toHaveBeenCalledWith('enabled', false);
  expect(setConnection).not.toHaveBeenCalled();

  // Revoking a lost phone never waits for the move: it touches only the pairings.
  const row = container.querySelector('[data-phone="d3"]')!;
  await act(async () => button('Revoke', row)!.click());
  await act(async () => button('Revoke', dialog()!)!.click());
  expect(calls('phone_revoke')).toEqual([['phone_revoke', { id: 'd3' }]]);
  expect(button('Rename', row)).toBeTruthy();
});

/** Phones while the move from wss:// waits to find `mac.tail1234.ts.net`. */
async function renderMoving(enabled: boolean, address = 'mac.tail1234.ts.net') {
  await act(async () =>
    root.render(
      <PhoneSettings
        connections={DEFAULT_CONNECTIONS}
        moving={address}
        phones={{ enabled, address, port: 8722 }}
        setConnection={setConnection}
        setPhone={setPhone}
        fail={fail}
      />,
    ),
  );
}

it('says, with phones off, that they move once on and their address can be found', async () => {
  status = { ...status, connections: null, endpoint: { state: 'off' }, listener: { state: 'off' } };
  await renderMoving(false);
  expect(statusText()).toBe(
    'Phones will move to the new connection when you turn them on and mac.tail1234.ts.net can be found.',
  );
  expect(container.querySelector('[data-search="connections.relays"]')).toBeNull();
  expect(button('Move phones now')).toBeUndefined();
  const allow = container.querySelector<HTMLInputElement>(
    '[data-search="connections.phones"] input',
  )!;
  expect(allow.checked).toBe(false);
  await act(async () => allow.click());
  expect(setPhone).toHaveBeenCalledWith('enabled', true);
  expect(setConnection).not.toHaveBeenCalled();
});

it('lets the user choose where phones connect when the address can’t be found, on the click alone', async () => {
  status = {
    ...status,
    connections: null,
    endpoint: { state: 'off' },
    listener: {
      state: 'waiting',
      address: 'mac.tail1234.ts.net',
      port: 8722,
      error: 'looking up mac.tail1234.ts.net: no such host',
    },
  };
  await renderMoving(true);
  const move = container.querySelector('.phone-move')!;
  expect(move.querySelector('legend')?.textContent).toBe(
    'Phones haven’t moved to the new connection yet: looking up mac.tail1234.ts.net: no such host. Choose where phones connect now:',
  );
  expect(move.textContent).toContain(
    'Router port mapping stays off; turn it on under Advanced if you want it.',
  );
  // It starts from this computer's Tailscale address, and nothing is moved yet.
  const boxes = () => [...move.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
  expect(boxes().map((box) => [box.parentElement?.textContent, box.checked])).toEqual([
    ['100.101.102.103 — Tailscale (utun4)', true],
    ['192.168.1.20 — Local network (en0)', false],
  ]);
  await act(async () => boxes()[1].click());
  expect(calls('phone_migrate')).toEqual([]);
  await act(async () => button('Move phones now', move)!.click());
  expect(calls('phone_migrate')).toEqual([
    ['phone_migrate', { listen: ['100.101.102.103', '192.168.1.20'] }],
  ]);

  // Every network, then a refusal said in the daemon's words.
  answering('phone_migrate', async () => {
    throw new Error('phones are off');
  });
  const everywhere = [...move.querySelectorAll<HTMLLabelElement>('label.phone-choice')].find(
    (label) => label.textContent === 'Every network interface',
  )!;
  await act(async () => everywhere.querySelector('input')!.click());
  expect(calls('phone_migrate')).toHaveLength(1);
  await act(async () => button('Move phones now', move)!.click());
  expect(calls('phone_migrate').at(-1)).toEqual(['phone_migrate', { listen: 'all' }]);
  expect(move.querySelector('[role="alert"]')?.textContent).toBe(
    'Couldn’t move phones: phones are off',
  );
});

it('says the older listener’s own reason, and moves only once the addresses are known', async () => {
  status = {
    ...status,
    connections: null,
    endpoint: { state: 'off' },
    listener: {
      state: 'waiting',
      address: '0.0.0.0',
      port: 8722,
      error: 'listening on 0.0.0.0:8722: Address already in use',
    },
  };
  const found = deferred<unknown>();
  answering('phone_addresses', () => found.promise);
  await renderMoving(true, '0.0.0.0');
  const move = container.querySelector('.phone-move')!;
  // The name resolved; the port is taken. Said as it is, not as a name gone.
  expect(move.querySelector('legend')?.textContent).toBe(
    'Phones haven’t moved to the new connection yet: listening on 0.0.0.0:8722: Address already in use. Choose where phones connect now:',
  );
  expect(move.textContent).not.toMatch(/can’t be found/);
  // Until this machine's addresses are known, the choice shown is not the one to send.
  expect(button('Move phones now', move)!.disabled).toBe(true);
  await act(async () =>
    found.resolve({
      addresses: [
        { address: '100.101.102.103', kind: 'tailscale', interface: 'utun4', private: true },
      ],
    }),
  );
  expect(button('Move phones now', move)!.disabled).toBe(false);
  await act(async () => button('Move phones now', move)!.click());
  expect(calls('phone_migrate')).toEqual([['phone_migrate', { listen: ['100.101.102.103'] }]]);
});

it('takes an empty address as a move that waits, said as this computer’s address', async () => {
  status = { ...status, connections: null, endpoint: { state: 'off' }, listener: { state: 'off' } };
  await renderMoving(false, '');
  expect(statusText()).toBe(
    'Phones will move to the new connection when you turn them on and this computer’s address can be found.',
  );
  expect(container.querySelector('[data-search="connections.relays"]')).toBeNull();
  expect(button('Pair a phone')).toBeUndefined();
});

it('shows router port mapping off by default, opt-in only with every network, and writes it', async () => {
  // Fresh install (portMapping absent): off by default, and clicking opts in.
  await render();
  const toggle = () =>
    container.querySelector<HTMLInputElement>('[data-search="connections.portMapping"] input')!;
  expect(toggle().checked).toBe(false);
  expect(toggle().disabled).toBe(false);
  expect(container.textContent).toContain('Off by default. When on, River Pilot asks your router');
  expect(container.textContent).toContain(
    'Once phones or port mapping are off, River Pilot stops renewing it, and the router drops it when its lease ends.',
  );
  expect(container.textContent).not.toContain('releases it');
  expect(container.textContent).not.toContain('stays off on a computer that moved');
  await act(async () => toggle().click());
  expect(setConnection).toHaveBeenLastCalledWith('portMapping', true, expect.any(Function));

  // Opted in: checked, and clicking turns it back off.
  await render({ ...on, portMapping: true });
  expect(toggle().checked).toBe(true);
  await act(async () => toggle().click());
  expect(setConnection).toHaveBeenLastCalledWith('portMapping', false, expect.any(Function));

  // Chosen addresses: never mapped even if portMapping is true, and said why.
  await render({ ...on, listen: ['100.101.102.103'], portMapping: true });
  expect(toggle().checked).toBe(false);
  expect(toggle().disabled).toBe(true);
  expect(container.textContent).toContain('Only with every network interface');

  // Migrated computers match fresh installs: off by default (whatever address
  // phones.toml named), no moved-only notice while default is off, and opt-in
  // works the same.
  const movedLine =
    'Router port mapping stays off on a computer that moved from the older connection until you turn it on here.';
  for (const address of ['0.0.0.0', '', 'mac.tail1234.ts.net']) {
    status = { ...status, setting: { enabled: true, address, port: 8722 } };
    act(() => root.unmount());
    root = createRoot(container);
    await render({ ...on, portMapping: false }, root, true);
    expect(toggle().checked, address).toBe(false);
    expect(container.textContent, address).not.toContain(movedLine);
  }
  await act(async () => toggle().click());
  expect(setConnection).toHaveBeenLastCalledWith('portMapping', true, expect.any(Function));
  await render({ ...on, portMapping: true }, root, true);
  expect(toggle().checked).toBe(true);
  expect(container.textContent).not.toContain(movedLine);
  // A fresh install with explicit false or chosen addresses on a moved computer: still off, no moved-only notice.
  status = { ...status, setting: { enabled: false, address: '0.0.0.0', port: 8722 } };
  act(() => root.unmount());
  root = createRoot(container);
  await render({ ...on, portMapping: false }, root, false);
  expect(toggle().checked).toBe(false);
  expect(container.textContent).not.toContain(movedLine);
  await render({ ...on, listen: ['100.101.102.103'], portMapping: false }, root, true);
  expect(toggle().disabled).toBe(true);
  expect(container.textContent).toContain('Only with every network interface');
  expect(container.textContent).not.toContain(movedLine);
});

it('says beside the settings why the daemon refused a change', async () => {
  setConnection.mockImplementation((_key, _value, failed?: (error: unknown) => void) =>
    failed?.(
      new Error(
        'Phones are still moving to the new connection (waiting for mac.tail1234.ts.net to resolve). Phones on the older app keep working.',
      ),
    ),
  );
  await render();
  await act(async () => radio('None: same network or VPN only').click());
  expect(container.querySelector('.phone-warning[role="alert"]')?.textContent).toBe(
    'Couldn’t save that change: Phones are still moving to the new connection (waiting for mac.tail1234.ts.net to resolve). Phones on the older app keep working.',
  );
  // The next change that saves clears it.
  setConnection.mockImplementation(() => {});
  await act(async () => radio('None: same network or VPN only').click());
  expect(setConnection).toHaveBeenLastCalledWith('relays', 'none', expect.any(Function));
  expect(container.querySelector('.phone-warning[role="alert"]')).toBeNull();
});

it('on a daemon running closed, pairs nothing and says its refusal beside the switch', async () => {
  // River Pilot's settings did not load, so the daemon runs closed:
  // it shows Config::closed()'s values (phones off, no connections.toml, no
  // move), runs no endpoint, and refuses a save of any setting it shows
  // closed, connections among them, so they never replace the user's.
  const closed =
    'River Pilot could not read its settings, so this one stays as you saved it. Fix the file River Pilot names and restart River Pilot to change it.';
  setConnection.mockImplementation((_key, _value, failed?: (error: unknown) => void) =>
    failed?.(new Error(closed)),
  );
  status = { ...status, connections: null, endpoint: { state: 'off' }, phones: [] };
  await render(DEFAULT_CONNECTIONS);
  const allow = container.querySelector<HTMLInputElement>(
    '[data-search="connections.phones"] input',
  )!;
  expect(allow.checked).toBe(false);
  expect(button('Pair a phone')!.disabled).toBe(true);
  await act(async () => allow.click());
  expect(setConnection).toHaveBeenLastCalledWith('phones', true, expect.any(Function));
  expect(container.querySelector('.phone-warning[role="alert"]')?.textContent).toBe(
    `Couldn’t save that change: ${closed}`,
  );
  // Nothing the daemon refused is taken as saved: no relays, no pairing.
  expect(container.querySelector('[data-search="connections.relays"]')).toBeNull();
  expect(button('Pair a phone')!.disabled).toBe(true);
});

it('says a daemon older than either connection is too old', async () => {
  await act(async () =>
    root.render(
      <PhoneSettings
        connections={undefined}
        phones={undefined}
        setConnection={setConnection}
        setPhone={setPhone}
        fail={fail}
      />,
    ),
  );
  expect(container.textContent).toContain('too old to let phones connect');
  expect(button('Pair a phone')).toBeUndefined();
});

it('re-reads phones status on river-pilot-resync so an open pane recovers after reconnect', async () => {
  status = { ...status, endpoint: { state: 'starting' }, phones: [] };
  await render();
  expect(statusText()).toBe('Starting…');
  expect(button('Pair a phone')!.disabled).toBe(true);
  // While the daemon link was down, the endpoint became ready and a phone paired.
  status = { ...status, endpoint: ready, phones: [direct] };
  await act(async () => emitResync!());
  expect(statusText()).toBe('Ready: phones can reach this computer from anywhere.');
  expect(button('Pair a phone')!.disabled).toBe(false);
  expect(container.textContent).toContain('Ada’s iPhone');
});
