import type { ConnectionsConfig, PhoneOfferState, PhoneStatus } from '../../types';

/**
 * Settings → Connections → Phones on a computer the update moved to Iroh:
 * public relays, the once-only notice still to show, and two phones, one
 * connected directly over Tailscale and one through a relay. Addresses are
 * from the documentation ranges, and the relay's name from the reserved
 * `.example` domain.
 */
export const phonesConnections: ConnectionsConfig = {
  phones: true,
  relays: 'public',
  listen: 'all',
  port: 41641,
};

export const phonesStatus: PhoneStatus = {
  connections: phonesConnections,
  endpoint: {
    state: 'ready',
    id: 'a3f1c9e27b5d4c08e6f2a7b19d3c5e8f0a2b4c6d8e1f3a5b7c9d0e2f4a6b8c0d',
    port: 41641,
    homeRelay: 'https://relay-b.example./',
    addrs: ['192.168.1.20:41641', '100.101.102.103:41641'],
    missing: [],
    relays: [{ url: 'https://relay-b.example./', state: 'connected' }],
    network: { udpV4: true, udpV6: false, publicV4: '198.51.100.4:41641' },
  },
  listener: { state: 'off' },
  notice: 'relays',
  duplicateKey: false,
  phones: [
    {
      id: '5be2f0c41d9a7e36b8c05f1a2d4e6b80',
      name: 'Sam’s iPhone',
      platform: 'ios',
      pairedAt: '2026-11-23T20:00:00.000Z',
      model: 'iPhone 17 Pro',
      os: 'iOS 27.1',
      appVersion: '1.4',
      connected: true,
      path: 'direct',
      ip: '100.101.102.7',
      ipKind: 'tailscale',
      lastActiveAt: '2026-11-30T09:12:00.000Z',
    },
    {
      id: '9c41a7e2b05d3f68e1c2a4b6d8f0e2a4',
      name: 'Pixel 10',
      platform: 'android',
      pairedAt: '2026-11-20T18:40:00.000Z',
      model: 'Pixel 10',
      os: 'Android 16',
      appVersion: '1.4',
      connected: false,
      path: 'relayed',
      relay: 'relay-b.example',
      reportedIp: '203.0.113.7',
      lastActiveAt: '2026-11-29T18:30:00.000Z',
    },
  ],
};

const OPENED = Date.now();

/** What Phones reads, with the code's state `offer`. */
export function phonesBackend(offer: PhoneOfferState, status: PhoneStatus = phonesStatus) {
  return {
    phones: status,
    phone_addresses: {
      addresses: [
        { address: '100.101.102.103', kind: 'tailscale', interface: 'utun4', private: true },
        { address: '192.168.1.20', kind: 'lan', interface: 'en0', private: true },
      ],
    },
    phone_pair: {
      offer: 'lab-offer',
      link: 'river-pilot://pair?v=2&node=a3f1c9e27b5d4c08e6f2a7b19d3c5e8f0a2b4c6d8e1f3a5b7c9d0e2f4a6b8c0d&relay=https%3A%2F%2Frelay-b.example.%2F&lookup=public&code=lab&host=lab&name=Lab',
      svg: '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="240"><rect width="240" height="240" fill="#fff"/></svg>',
      text: '',
      // Ten minutes from when the lab opened.
      expiresAt: OPENED + 10 * 60_000,
    },
    phone_pair_state: offer,
    phone_pair_cancel: {},
    phone_allow: { device: 'lab-device', name: 'Sam’s iPad' },
    phone_deny: {},
    phone_notice_dismiss: {},
  };
}

/** A phone that presented the code and waits for Allow. */
export const waitingPhone: PhoneOfferState = {
  state: 'awaitingApproval',
  attempt: 'lab-attempt',
  name: 'Sam’s iPad',
  platform: 'ios',
  model: 'iPad Air',
  os: 'iPadOS 27.1',
  appVersion: '1.4',
  digits: '418207',
  remaining: 540,
};

/**
 * A computer whose move from `wss://` waits: phones were on at a name that
 * does not resolve yet, so there is no `connections.toml`, and the older
 * listener serves the phones paired before.
 */
export const movingStatus: PhoneStatus = {
  setting: { enabled: true, address: 'sams-mac.tail1234.ts.net', port: 8722 },
  connections: null,
  endpoint: { state: 'off' },
  listener: {
    state: 'listening',
    address: 'sams-mac.tail1234.ts.net',
    port: 8722,
    bound: ['100.101.102.103'],
    private: true,
  },
  notice: null,
  duplicateKey: false,
  phones: [
    {
      id: '2d7e9b41c6a8f0e3b5d1c7a9e2f4b6d8',
      name: 'Sam’s iPhone',
      platform: 'ios',
      pairedAt: '2026-10-02T09:00:00.000Z',
      connected: true,
      path: 'wss',
      ip: '100.101.102.7',
      ipKind: 'tailscale',
      lastSeenAt: '2026-11-30T09:10:00.000Z',
    },
  ],
};

/** The same computer once its name is gone: the older listener can't find it. */
export const goneStatus: PhoneStatus = {
  ...movingStatus,
  listener: {
    state: 'waiting',
    address: 'sams-mac.tail1234.ts.net',
    port: 8722,
    error: 'looking up sams-mac.tail1234.ts.net: no such host',
  },
  phones: movingStatus.phones.map((phone) => ({ ...phone, connected: false })),
};
