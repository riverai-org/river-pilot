// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { backend } from '../src/api';
import { copyText } from '../src/clipboard';
import { PhoneSettings } from '../src/PhoneSettings';
import type { PhoneOfferState, PhonesConfig, PhoneStatusV1 as PhoneStatus } from '../src/types';

// A daemon from before Iroh (`connections` absent from its config) keeps
// today's controls: an address and port, version 1 codes, and its own list.

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn() }));
vi.mock('../src/clipboard', () => ({ copyText: vi.fn(async () => {}) }));

let container: HTMLDivElement;
let root: Root;
let status: PhoneStatus;
let offer: PhoneOfferState;
let emitPhones: ((status: PhoneStatus) => void) | undefined;
const fail = vi.fn();
const setPhone = vi.fn();
const setConnection = vi.fn();

const listening: PhoneStatus['listener'] = {
  state: 'listening',
  address: 'ada-mac.tail1234.ts.net',
  port: 8722,
  bound: ['100.101.102.103'],
  private: true,
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  status = { listener: { state: 'off' }, phones: [] };
  offer = { state: 'open', expiresAt: Date.now() + 600_000 };
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    if (event === 'river-pilot-phones')
      emitPhones = (payload) =>
        (handler as (event: { payload: PhoneStatus }) => void)({ payload } as never);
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
          link: 'river-pilot://pair?v=1&url=wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient&pin=p&code=c&host=h&name=n',
          svg: '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
          text: '',
          expiresAt: Date.now() + 600_000,
        };
      case 'phone_pair_state':
        return offer;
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

async function render(phones: PhonesConfig | undefined) {
  await act(async () =>
    root.render(
      <PhoneSettings
        connections={undefined}
        phones={phones}
        setConnection={setConnection}
        setPhone={setPhone}
        fail={fail}
      />,
    ),
  );
}

/** A phone setting the daemon applies, listening there. */
const on: PhonesConfig = { enabled: true, address: 'ada-mac.tail1234.ts.net', port: 8722 };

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

const pairing = {
  offer: 'offer-1',
  link: 'river-pilot://pair?v=1&url=wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient&pin=p&code=c&host=h&name=n',
  svg: '<svg xmlns="http://www.w3.org/2000/svg"></svg>',
  text: '',
  expiresAt: 0,
};

const button = (text: string) =>
  [...container.querySelectorAll('button')].find((element) => element.textContent === text);
const calls = (method: string) =>
  vi.mocked(backend).mock.calls.filter(([called]) => called === method);
const statusText = () => container.querySelector('[role="status"]')?.textContent;

it('is off by default and never depends on a relay', async () => {
  await render({ enabled: false, address: '', port: 8722 });
  const allow = container.querySelector<HTMLInputElement>('[data-search="phones.enabled"] input')!;
  expect(allow.checked).toBe(false);
  expect(statusText()).toBe('Phones can’t connect to this computer.');
  expect(container.textContent).not.toMatch(/relay|open\s+on the phone/i);
  expect(button('Pair a phone')!.disabled).toBe(true);
  await act(async () => allow.click());
  expect(setPhone).toHaveBeenCalledWith('enabled', true);
});

it('offers the MagicDNS name, Tailscale and LAN addresses, and any other', async () => {
  await render({ enabled: true, address: '', port: 8722 });
  const select = container.querySelector<HTMLSelectElement>('select')!;
  expect([...select.options].map((option) => option.textContent)).toEqual([
    'Choose an address',
    'ada-mac.tail1234.ts.net — Tailscale name',
    '100.101.102.103 — Tailscale (utun4)',
    '192.168.1.20 — Local network (en0)',
    'Another address or name…',
  ]);
  expect(statusText()).toBe('Choose the address your phone uses to reach this computer.');
  await act(async () => {
    select.value = 'ada-mac.tail1234.ts.net';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  expect(setPhone).toHaveBeenCalledWith('address', 'ada-mac.tail1234.ts.net');

  await act(async () => {
    select.value = select.options[4].value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  const other = container.querySelector<HTMLInputElement>('input[aria-label="Address or name"]')!;
  await act(async () => {
    other.value = ' mac.local ';
    other.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
  });
  expect(setPhone).toHaveBeenLastCalledWith('address', 'mac.local');
});

it('says where phones connect and warns when the internet may reach it', async () => {
  status = { listener: listening, phones: [] };
  await render({ enabled: true, address: 'ada-mac.tail1234.ts.net', port: 8722 });
  expect(statusText()).toBe('Phones can connect at ada-mac.tail1234.ts.net, port 8722.');
  expect(container.querySelector('.phone-warning')).toBeNull();
  await act(async () =>
    emitPhones!({
      listener: { ...listening, bound: ['203.0.113.9'], private: false },
      phones: [],
    }),
  );
  expect(container.querySelector('.phone-warning')?.textContent).toContain(
    'The internet may reach this address',
  );
  await act(async () =>
    emitPhones!({
      listener: {
        state: 'waiting',
        address: 'mac.tail1234.ts.net',
        port: 8722,
        error: 'Tailscale is not running',
      },
      phones: [],
    }),
  );
  expect(statusText()).toBe('Can’t accept phones yet: Tailscale is not running. Retrying.');
});

it('pairs a phone with a one-time QR code and link, then shows who paired', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  status = { listener: listening, setting: on, phones: [] };
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  const qr = container.querySelector<HTMLImageElement>('.phone-pairing img')!;
  expect(qr.src).toMatch(/^data:image\/svg\+xml;utf8,/);
  const link = container.querySelector<HTMLInputElement>('input[aria-label="Pairing link"]')!;
  expect(link.value).toMatch(/^river-pilot:\/\/pair\?v=1&url=/);
  expect(container.textContent).toContain('Treat it like a password');
  await act(async () => button('Copy link')!.click());
  expect(copyText).toHaveBeenCalledWith(link.value);
  expect(button('Copied')).toBeTruthy();

  offer = { state: 'paired', device: 'd1', name: 'Ada’s iPhone' };
  await act(async () => vi.advanceTimersByTime(1000));
  expect(container.querySelector('.phone-pairing')?.textContent).toContain('Paired Ada’s iPhone.');
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.querySelector('.phone-pairing img')).toBeNull();
  await act(async () => button('Done')!.click());
  expect(container.querySelector('.phone-pairing')).toBeNull();
  expect(calls('phone_pair_cancel')).toEqual([]);
});

it('cancels an open code when the panel closes or Settings goes away', async () => {
  status = { listener: listening, setting: on, phones: [] };
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  await act(async () => button('Cancel')!.click());
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);

  await act(async () => button('Pair a phone')!.click());
  act(() => root.unmount());
  expect(calls('phone_pair_cancel')).toHaveLength(2);
  root = createRoot(container);
});

it('lists paired phones and revokes one', async () => {
  status = {
    listener: listening,
    phones: [
      {
        id: 'd1',
        name: 'Ada’s iPhone',
        platform: 'ios',
        publicKey: 'k',
        pairedAt: '2026-11-23T20:00:00.000Z',
        lastSeenAt: '2026-11-23T21:00:00.000Z',
        connected: true,
      },
      {
        id: 'd2',
        name: 'Pixel',
        platform: 'android',
        publicKey: 'k2',
        pairedAt: '2026-11-20T20:00:00.000Z',
        connected: false,
      },
    ],
  };
  await render({ enabled: true, address: 'ada-mac.tail1234.ts.net', port: 8722 });
  const rows = [...container.querySelectorAll('[aria-label="Paired phones"] li')];
  expect(rows.map((row) => row.querySelector('strong')?.textContent)).toEqual([
    'Ada’s iPhone',
    'Pixel',
  ]);
  expect(rows[0].textContent).toContain('iPhone · paired');
  expect(rows[0].textContent).toContain('connected');
  expect(rows[1].textContent).toContain('not seen since pairing');
  await act(async () => rows[1].querySelector('button')!.click());
  expect(calls('phone_revoke')).toEqual([['phone_revoke', { id: 'd2' }]]);
});

it('shows a phone’s name whole, however long, with the row shortening it', async () => {
  const name = `Ada’s ${'very '.repeat(200)}long iPhone`;
  status = {
    listener: listening,
    phones: [
      {
        id: 'd1',
        name,
        platform: 'ios',
        publicKey: 'k',
        pairedAt: '2026-11-23T20:00:00.000Z',
        connected: true,
      },
    ],
  };
  await render({ enabled: true, address: 'ada-mac.tail1234.ts.net', port: 8722 });
  const shown = container.querySelector('[aria-label="Paired phones"] li strong');
  expect(shown?.textContent).toBe(name);
  expect(shown?.getAttribute('title')).toBe(name);
});

it('unpairs every phone only after a second click', async () => {
  await render({ enabled: true, address: 'ada-mac.tail1234.ts.net', port: 8722 });
  await act(async () => button('Unpair every phone…')!.click());
  expect(calls('phone_reset')).toEqual([]);
  await act(async () => button('Unpair every phone')!.click());
  expect(calls('phone_reset')).toEqual([['phone_reset', {}]]);
});

it('never shows a code that arrives after its panel closed, and cancels it', async () => {
  status = { listener: listening, setting: on, phones: [] };
  const made = [deferred<unknown>(), deferred<unknown>()];
  let opened = 0;
  answering('phone_pair', () => made[opened++].promise);
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  expect(container.textContent).toContain('Making a code…');
  await act(async () => button('Cancel')!.click());
  await act(async () => made[0].resolve({ ...pairing, expiresAt: Date.now() + 600_000 }));
  expect(container.querySelector('.phone-pairing')).toBeNull();
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);

  // Settings closing while a code is made: the code is cancelled when it comes.
  await act(async () => button('Pair a phone')!.click());
  act(() => root.unmount());
  await act(async () =>
    made[1].resolve({ ...pairing, offer: 'offer-2', expiresAt: Date.now() + 600_000 }),
  );
  expect(calls('phone_pair_cancel')).toEqual([
    ['phone_pair_cancel', { offer: 'offer-1' }],
    ['phone_pair_cancel', { offer: 'offer-2' }],
  ]);
  root = createRoot(container);
});

it('drops the code when it expires, and a new code never shows the old one', async () => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  status = { listener: listening, setting: on, phones: [] };
  const second = deferred<unknown>();
  let opened = 0;
  answering('phone_pair', async () =>
    opened++ === 0 ? { ...pairing, expiresAt: Date.now() + 3_000 } : second.promise,
  );
  // Status requests stall: the local deadline alone ends the code.
  answering('phone_pair_state', () => new Promise(() => {}));
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
  await act(async () => vi.advanceTimersByTime(3_000));
  expect(container.textContent).toContain('This code expired before a phone used it.');
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.innerHTML).not.toContain('code=c');
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);

  await act(async () => button('New code')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.textContent).toContain('Making a code…');
  expect(container.innerHTML).not.toContain('code=c');
});

it('hides a code a phone is using, and hears a slow answer', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  status = { listener: listening, setting: on, phones: [] };
  const answers: ReturnType<typeof deferred<unknown>>[] = [];
  answering('phone_pair_state', () => {
    const answer = deferred<unknown>();
    answers.push(answer);
    return answer.promise;
  });
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  await act(async () => vi.advanceTimersByTime(1000));
  expect(answers).toHaveLength(1);
  // Three seconds pass before the daemon answers; only one request is out.
  await act(async () => vi.advanceTimersByTime(3000));
  expect(answers).toHaveLength(1);
  await act(async () => answers[0].resolve({ state: 'pairing' }));
  expect(container.textContent).toContain('A phone is pairing…');
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  await act(async () => vi.advanceTimersByTime(1000));
  await act(async () => vi.advanceTimersByTime(5000));
  await act(async () => answers[1].resolve({ state: 'paired', device: 'd1', name: 'Pixel' }));
  expect(container.textContent).toContain('Paired Pixel.');
  // A code a phone is using was spent: closing cancels nothing.
  await act(async () => button('Done')!.click());
  expect(calls('phone_pair_cancel')).toEqual([]);
});

it('moves focus into the pairing panel and back to Pair a phone', async () => {
  status = { listener: listening, setting: on, phones: [] };
  await render(on);
  const trigger = button('Pair a phone')!;
  trigger.focus();
  await act(async () => trigger.click());
  const heading = container.querySelector<HTMLElement>('#phone-pairing-heading')!;
  expect(document.activeElement).toBe(heading);
  expect(container.querySelector('[role="group"]')?.getAttribute('aria-labelledby')).toBe(
    'phone-pairing-heading',
  );
  await act(async () => button('Cancel')!.click());
  expect(document.activeElement).toBe(button('Pair a phone'));
});

it('says turning phones off is under way until the listener stops', async () => {
  status = { listener: listening, setting: on, phones: [] };
  await render({ ...on, enabled: false });
  expect(statusText()).toBe(
    'Stopping… phones can still connect until this computer stops listening.',
  );
  expect(button('Pair a phone')!.disabled).toBe(true);
  await act(async () =>
    emitPhones!({ listener: { state: 'off' }, setting: { ...on, enabled: false }, phones: [] }),
  );
  expect(statusText()).toBe('Phones can’t connect to this computer.');

  // An address not yet applied offers no code for the old one.
  await render({ ...on, address: '192.168.1.20' });
  await act(async () => emitPhones!({ listener: listening, setting: on, phones: [] }));
  expect(statusText()).toBe('Applying…');
  expect(button('Pair a phone')!.disabled).toBe(true);
});

it('reports what fails and never takes a failed read for no phones', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  const broken = new Error('daemon unreachable');
  answering('phones', async () => {
    throw broken;
  });
  answering('phone_addresses', async () => {
    throw broken;
  });
  await render(on);
  expect(container.textContent).toContain('Loading paired phones…');
  expect(container.textContent).not.toContain('No phones are paired');
  expect(fail).toHaveBeenCalledWith(broken);
  expect(fail).toHaveBeenCalledTimes(2);

  await act(async () => emitPhones!({ listener: listening, setting: on, phones: [] }));
  answering('phone_pair_state', async () => {
    throw broken;
  });
  answering('phone_pair_cancel', async () => {
    throw broken;
  });
  await act(async () => button('Pair a phone')!.click());
  // Polling fails over and over; it is reported once.
  for (let tick = 0; tick < 4; tick++) await act(async () => vi.advanceTimersByTime(2000));
  expect(fail).toHaveBeenCalledTimes(3);
  await act(async () => button('Cancel')!.click());
  expect(fail).toHaveBeenCalledTimes(4);
});

it('keeps each revocation pending on its own, and copying shows at once', async () => {
  status = {
    listener: listening,
    setting: on,
    phones: ['d1', 'd2'].map((id) => ({
      id,
      name: id,
      platform: 'ios' as const,
      publicKey: id,
      pairedAt: '2026-11-23T20:00:00.000Z',
      connected: false,
    })),
  };
  const revokes = new Map<string, ReturnType<typeof deferred<unknown>>>();
  answering('phone_revoke', (args) => {
    const answer = deferred<unknown>();
    revokes.set((args as { id: string }).id, answer);
    return answer.promise;
  });
  await render(on);
  const revoke = (id: string) =>
    container.querySelector<HTMLButtonElement>(`[data-phone="${id}"] button`)!;
  await act(async () => revoke('d1').click());
  await act(async () => revoke('d2').click());
  expect([revoke('d1').disabled, revoke('d2').disabled]).toEqual([true, true]);
  await act(async () => revokes.get('d2')!.resolve({}));
  expect([revoke('d1').disabled, revoke('d2').disabled]).toEqual([true, false]);
  expect(revoke('d1').textContent).toBe('Revoking…');

  const copied = deferred<void>();
  vi.mocked(copyText).mockImplementationOnce(() => copied.promise);
  await act(async () => button('Pair a phone')!.click());
  await act(async () => button('Copy link')!.click());
  expect(button('Copying…')?.disabled).toBe(true);
  await act(async () => copied.resolve());
  expect(button('Copied')).toBeTruthy();
});

it('says an older daemon cannot let phones connect', async () => {
  await render(undefined);
  expect(container.textContent).toContain('too old to let phones connect');
  expect(button('Pair a phone')).toBeUndefined();
});

it('never shows a code that expired on its way, and ends one at its deadline', async () => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  status = { listener: listening, setting: on, phones: [] };
  let opened = 0;
  answering('phone_pair', async () =>
    opened++ === 0
      ? { ...pairing, expiresAt: Date.now() - 1 }
      : { ...pairing, offer: 'offer-2', expiresAt: Date.now() + 1_500 },
  );
  answering('phone_pair_state', () => new Promise(() => {}));
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  expect(container.textContent).toContain('This code expired before a phone used it.');
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(calls('phone_pair_cancel')).toEqual([['phone_pair_cancel', { offer: 'offer-1' }]]);

  await act(async () => button('New code')!.click());
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeTruthy();
  await act(async () => vi.advanceTimersByTime(1_500));
  expect(container.querySelector('input[aria-label="Pairing link"]')).toBeNull();
  expect(container.textContent).toContain('This code expired before a phone used it.');
});

it('offers no code while the daemon listens elsewhere, even one that reports no setting', async () => {
  // A daemon from before it reported its setting: its listener alone says where it is.
  status = { listener: { ...listening, address: '192.168.1.20' }, phones: [] };
  await render({ ...on, address: '192.168.1.21' });
  expect(button('Pair a phone')!.disabled).toBe(true);
  await act(async () =>
    emitPhones!({ listener: { ...listening, address: '192.168.1.21' }, phones: [] }),
  );
  expect(button('Pair a phone')!.disabled).toBe(false);
});

it('reports a failed subscription and subscribes again, keeping what it loaded', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  status = { listener: listening, setting: on, phones: [] };
  const broken = new Error('no event bridge');
  const before = vi.mocked(listen).getMockImplementation()!;
  vi.mocked(listen).mockImplementationOnce(async () => {
    throw broken;
  });
  await render(on);
  expect(fail).toHaveBeenCalledWith(broken);
  expect(statusText()).toBe('Phones can connect at ada-mac.tail1234.ts.net, port 8722.');
  vi.mocked(listen).mockImplementation(before);
  await act(async () => vi.advanceTimersByTime(5000));
  await act(async () =>
    emitPhones!({
      listener: { state: 'waiting', address: on.address, port: 8722, error: 'x' },
      phones: [],
    }),
  );
  expect(statusText()).toBe('Can’t accept phones yet: x. Retrying.');
});

it('gives focus to Allow phones to connect when Pair a phone is no longer available', async () => {
  status = { listener: listening, setting: on, phones: [] };
  await render(on);
  await act(async () => button('Pair a phone')!.click());
  await act(async () => emitPhones!({ listener: { state: 'off' }, setting: on, phones: [] }));
  button('Cancel')!.focus();
  await act(async () => button('Cancel')!.click());
  expect(document.activeElement).toBe(
    container.querySelector('[data-search="phones.enabled"] input'),
  );
});

it('never lets an older status read replace the one after a resubscription', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  const answers: ReturnType<typeof deferred<unknown>>[] = [];
  answering('phones', () => {
    const answer = deferred<unknown>();
    answers.push(answer);
    return answer.promise;
  });
  const before = vi.mocked(listen).getMockImplementation()!;
  vi.mocked(listen).mockImplementationOnce(async () => {
    throw new Error('no event bridge');
  });
  await render(on);
  vi.mocked(listen).mockImplementation(before);
  await act(async () => vi.advanceTimersByTime(5000));
  expect(answers).toHaveLength(2);
  await act(async () => answers[1].resolve({ listener: listening, setting: on, phones: [] }));
  expect(statusText()).toBe('Phones can connect at ada-mac.tail1234.ts.net, port 8722.');
  await act(async () => answers[0].resolve({ listener: { state: 'off' }, phones: [] }));
  expect(statusText()).toBe('Phones can connect at ada-mac.tail1234.ts.net, port 8722.');
  expect(button('Pair a phone')!.disabled).toBe(false);
});
