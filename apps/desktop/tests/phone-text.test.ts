import { expect, it } from 'vitest';
import {
  applied,
  connectionKind,
  describe as statusLine,
  deviceType,
  lastActive,
  parseRelays,
  portMapped,
  relayHost,
} from '../src/phoneText';
import { phonesFlow } from '../src/PrivacySettings';
import { spaced } from '../src/PhonePairing';
import type { ConnectionsConfig, PhoneEndpoint, PhoneStatus } from '../src/types';

const on: ConnectionsConfig = { phones: true, relays: 'public', listen: 'all', port: 41641 };
const relay = 'https://relay-b.example./';
const ready: Extract<PhoneEndpoint, { state: 'ready' }> = {
  state: 'ready',
  id: 'e1',
  port: 41641,
  homeRelay: relay,
  addrs: ['192.168.1.20:41641'],
  missing: [],
  relays: [{ url: relay, state: 'connected' }],
  network: { udpV4: true, udpV6: false, publicV4: '198.51.100.4:41641' },
};
const status = (endpoint: PhoneEndpoint, connections = on): PhoneStatus => ({
  connections,
  endpoint,
  listener: { state: 'off' },
  phones: [],
});

it('names a phone’s type as it reported it, and an older app as one', () => {
  expect(
    deviceType({ platform: 'ios', model: 'iPhone 17 Pro', os: 'iOS 27.1', appVersion: '1.4' }),
  ).toBe('iPhone 17 Pro · iOS 27.1 · River Pilot 1.4');
  expect(deviceType({ platform: 'android', os: 'Android 16', appVersion: '1.4' })).toBe(
    'Android · Android 16 · River Pilot 1.4',
  );
  expect(deviceType({ platform: 'ios' })).toBe('Older River Pilot app');
});

it('names each connection: Iroh direct or relayed, or the older app’s wss://', () => {
  expect(connectionKind({ path: 'direct' })).toBe('Iroh, direct');
  expect(connectionKind({ path: 'relayed' })).toBe('Iroh, relayed');
  expect(connectionKind({ path: 'wss' })).toBe('Older app (wss://)');
  expect(connectionKind({})).toBe('Not connected since pairing');
  // Paired before the update and seen since: wss://, the only path there was.
  expect(connectionKind({ lastSeenAt: '2026-11-01T12:00:00.000Z' })).toBe('Older app (wss://)');
});

it('says “Connected now” while connected, and otherwise when it was last active', () => {
  expect(lastActive({ connected: true, lastActiveAt: '2026-11-29T10:00:00Z' })).toBe(
    'Connected now',
  );
  expect(lastActive({ connected: false })).toBe('Not since pairing');
  expect(lastActive({ connected: false, lastActiveAt: '2026-11-29T10:00:00Z' })).toMatch(/2026/);
});

it('takes only https relays with a host, each once', () => {
  expect(parseRelays('https://relay.example.com')).toEqual({
    urls: ['https://relay.example.com'],
  });
  expect(parseRelays(' https://a.example.com, https://b.example.com ')).toEqual({
    urls: ['https://a.example.com', 'https://b.example.com'],
  });
  expect(parseRelays('')).toHaveProperty('error');
  expect(parseRelays('http://relay.example.com')).toHaveProperty('error');
  expect(parseRelays('relay.example.com')).toHaveProperty('error');
  expect(parseRelays('https://a.example.com https://a.example.com/')).toHaveProperty('error');
  expect(relayHost('https://relay-b.example./')).toBe('relay-b.example');
});

it('takes a setting as applied only once the daemon runs with it', () => {
  expect(applied(on, on)).toBe(true);
  expect(applied({ ...on, relays: 'none' }, on)).toBe(false);
  // Relays told apart on their own, whatever lookup says.
  expect(applied({ ...on, relays: 'none', lookup: 'public' }, { ...on, lookup: 'public' })).toBe(
    false,
  );
  expect(
    applied(
      { ...on, relays: ['https://a.example.com'] },
      { ...on, relays: ['https://b.example.com/'] },
    ),
  ).toBe(false);
  expect(
    applied(
      { ...on, relays: ['https://r.example.com'] },
      { ...on, relays: ['https://r.example.com/'] },
    ),
  ).toBe(true);
  // Automatic lookup is n0's with public relays.
  expect(applied(on, { ...on, lookup: 'public' })).toBe(true);
  expect(applied({ ...on, relays: 'none' }, { ...on, relays: 'none', lookup: 'public' })).toBe(
    false,
  );
  // A port left to the first start matches the one it picked.
  expect(applied({ ...on, port: 0 }, on)).toBe(true);
  expect(applied({ ...on, port: 41642 }, on)).toBe(false);
  // No file yet: only "off" is applied.
  expect(applied({ ...on, phones: false }, null)).toBe(true);
  expect(applied(on, null)).toBe(false);
});

it('says whether phones can reach this computer, from where, or why not', () => {
  expect(statusLine(on, undefined, true)).toBe('Checking…');
  expect(statusLine(on, status(ready), true)).toBe(
    'Ready: phones can reach this computer from anywhere.',
  );
  const none = { ...on, relays: 'none' as const };
  expect(statusLine(none, status({ ...ready, homeRelay: null, relays: [] }, none), true)).toBe(
    'Ready: direct only. Phones on the same network or a VPN can connect.',
  );
  expect(
    statusLine(none, status({ ...ready, homeRelay: null, relays: [], addrs: [] }, none), true),
  ).toBe('Not ready: this computer has no network address phones can reach.');
  expect(
    statusLine(
      on,
      status({ ...ready, homeRelay: null, relays: [{ url: relay, state: 'connecting' }] }),
      true,
    ),
  ).toBe('Connecting to the relay… Phones on the same network or a VPN can connect meanwhile.');
  expect(statusLine(on, status({ ...ready, homeRelay: null, relays: [], addrs: [] }), true)).toBe(
    'Connecting to the relay…',
  );
  expect(
    statusLine(
      on,
      status({
        ...ready,
        homeRelay: null,
        relays: [{ url: relay, state: 'unreachable', error: 'connection refused' }],
      }),
      true,
    ),
  ).toBe(
    'Can’t reach the relay relay-b.example: connection refused. Phones on the same network or a VPN can connect.',
  );
  expect(
    statusLine(
      on,
      status({
        ...ready,
        homeRelay: null,
        addrs: [],
        relays: [{ url: relay, state: 'unreachable' }],
      }),
      true,
    ),
  ).toBe('Can’t reach the relay relay-b.example.');
  // One relay of several connected is enough.
  expect(
    statusLine(
      on,
      status({
        ...ready,
        relays: [
          { url: relay, state: 'unreachable', error: 'timed out' },
          { url: 'https://relay-a.example./', state: 'connected' },
        ],
      }),
      true,
    ),
  ).toBe('Ready: phones can reach this computer from anywhere.');
  expect(statusLine(on, status({ ...ready, network: { udpV4: false, udpV6: false } }), true)).toBe(
    'Ready: phones can reach this computer from anywhere, through the relay. No UDP: this network blocks it, so phones can’t connect directly.',
  );
  expect(statusLine(on, status({ ...ready, network: { udpV4: false, udpV6: true } }), true)).toBe(
    'Ready: phones can reach this computer from anywhere.',
  );
  expect(
    statusLine(
      on,
      status({ state: 'failed', port: 41641, error: 'Address in use', portInUse: true }),
      true,
    ),
  ).toBe(
    'Not ready: UDP port 41641 is in use by another program. Choose another port under Advanced.',
  );
  expect(
    statusLine(
      on,
      status({ state: 'failed', port: 41641, error: 'no network', portInUse: false }),
      true,
    ),
  ).toBe('Not ready: no network');
  expect(statusLine(on, status({ state: 'starting' }), true)).toBe('Starting…');
  expect(statusLine(on, status(ready), false)).toBe('Applying…');
  expect(statusLine({ ...on, phones: false }, status(ready), true)).toBe(
    'Stopping… phones can still connect until this computer stops listening.',
  );
  expect(statusLine({ ...on, phones: false }, status({ state: 'off' }), true)).toBe(
    'Phones can’t connect to this computer.',
  );
});

it('spaces the digits as both ends show them', () => {
  expect(spaced('418207')).toBe('418 207');
  expect(spaced('000042')).toBe('000 042');
});

it('names the relay in “Where your data goes” only while phones are allowed', () => {
  expect(phonesFlow(null)).toMatch(/^Off until you let phones connect/);
  expect(phonesFlow({ ...on, phones: false })).not.toMatch(/relay/);
  const allowed = phonesFlow(on);
  expect(allowed).toContain(
    'While phones are allowed, this computer stays connected to one of n0.computer’s public relays, and a phone’s connection may start there or stay there.',
  );
  expect(allowed).toContain(
    'The relay sees both devices’ addresses and the timing of their traffic, never its content.',
  );
  // Lookup, on by default with public relays.
  expect(allowed).toContain(
    'publishes which relay it is on, never its addresses, to n0.computer’s DNS',
  );
  expect(phonesFlow({ ...on, lookup: 'none' })).not.toMatch(/lookup/i);
  const own = phonesFlow({ ...on, relays: ['https://relay.example.com/'] });
  expect(own).toContain('stays connected to your relay, relay.example.com');
  // Lookup defaults to none with your own relay.
  expect(own).not.toMatch(/lookup/i);
  expect(
    phonesFlow({
      ...on,
      relays: ['https://relay.example.com/'],
      lookup: 'https://dns.example.com/pkarr',
    }),
  ).toContain('to dns.example.com');
  expect(phonesFlow({ ...on, relays: 'none' })).toContain('No relay is used');
  // A daemon from before Iroh: phones connect straight to it.
  expect(phonesFlow(undefined)).toContain('straight to this computer');
  // Still moving phones from wss://: the older path, no relay.
  const moving = phonesFlow(null, { on: true, address: 'mac.tail1234.ts.net' });
  expect(moving).toContain('straight to this computer over the older connection');
  expect(moving).toContain('River Pilot is moving them to its new connection.');
  expect(moving).not.toMatch(/relay|Off until/);
  // Moving, with phones off: nothing connects until they are turned on.
  const off = phonesFlow(null, { on: false, address: 'mac.tail1234.ts.net' });
  expect(off).toMatch(/^Off until you let phones connect/);
  expect(off).toContain(
    'move to the new connection once you turn them on and mac.tail1234.ts.net can be found',
  );
  // An empty address is still a move that waits.
  expect(phonesFlow(null, { on: false, address: '' })).toContain(
    'once you turn them on and this computer’s address can be found',
  );
  expect(phonesFlow(null, { on: true, address: '' })).toContain('over the older connection');
  // Router port mapping, off by default; said only when turned on with every network.
  expect(allowed).not.toMatch(/port mapping/);
  expect(phonesFlow({ ...on, portMapping: false })).not.toMatch(/port mapping/);
  expect(phonesFlow({ ...on, portMapping: true })).toContain('router port mapping');
  expect(phonesFlow({ ...on, listen: ['100.101.102.103'], portMapping: true })).not.toMatch(
    /port mapping/,
  );
  expect(phonesFlow({ ...on, relays: 'none' })).not.toMatch(/port mapping/);
  expect(phonesFlow({ ...on, relays: 'none', portMapping: true })).toContain('router port mapping');
});

it('maps the router port only when turned on with every network interface', () => {
  expect(portMapped(on)).toBe(false);
  expect(portMapped({ ...on, portMapping: true })).toBe(true);
  expect(portMapped({ ...on, portMapping: false })).toBe(false);
  expect(portMapped({ ...on, listen: ['100.101.102.103'], portMapping: true })).toBe(false);
  // Absent and false both mean off; turning on is not applied until the daemon runs with it.
  expect(applied({ ...on, portMapping: false }, on)).toBe(true);
  expect(applied({ ...on, portMapping: true }, on)).toBe(false);
  expect(applied({ ...on, portMapping: true }, { ...on, portMapping: true })).toBe(true);
});
