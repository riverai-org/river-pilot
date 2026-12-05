import { describe, expect, it } from 'vitest';
import { pairFakePhone, readPairingLink, redactPairingLink } from './fake-phone.mjs';

const VALID_V2_LINK =
  'river-pilot://pair?v=2&node=abcdef0123&addr=127.0.0.1%3A41234&code=supersecretcode&host=host-1&name=devbox';

describe('readPairingLink (v2 Iroh links)', () => {
  it('reads a version 2 link with repeatable relays, addresses, and lookup', () => {
    const link =
      'river-pilot://pair?v=2&node=abcdef0123&relay=https%3A%2F%2Frelay-a.example%2F&relay=https%3A%2F%2Frelay-b.example%2F&lookup=public&addr=127.0.0.1%3A41234&code=secretcode&host=host-1&name=devbox';
    expect(readPairingLink(link)).toEqual({
      version: '2',
      node: 'abcdef0123',
      code: 'secretcode',
      host: 'host-1',
      name: 'devbox',
      relays: ['https://relay-a.example/', 'https://relay-b.example/'],
      addrs: ['127.0.0.1:41234'],
      lookup: 'public',
    });
  });

  it('rejects a version 1 link or missing fields while redacting the secret code', () => {
    expect(() =>
      readPairingLink(
        'river-pilot://pair?v=1&url=wss%3A%2F%2F127.0.0.1%3A1234%2Fclient&pin=abc&code=secret123&host=h&name=n',
      ),
    ).toThrow(/version 2/);
    try {
      readPairingLink('river-pilot://pair?v=2&code=topsecret999&host=h&name=n');
      expect.unreachable('missing node must throw');
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      expect(message).toMatch(/has no node/);
      expect(message).not.toContain('topsecret999');
      expect(message).toContain('redacted');
    }
    expect(redactPairingLink(VALID_V2_LINK)).not.toContain('supersecretcode');
  });
});

describe('pairFakePhone process handling', () => {
  it('settles cleanly without hanging when spawn fails with ENOENT', async () => {
    await expect(
      pairFakePhone(VALID_V2_LINK, {
        binary: '/nonexistent/river-pilot-test-phone-missing-binary',
        approve: () => {},
      }),
    ).rejects.toThrow(/ENOENT|closed/);
  });

  it('handles early child exit without throwing uncaught EPIPE', async () => {
    // Child exits immediately before reading stdin, then tests a post-welcome exit too.
    await expect(
      pairFakePhone(VALID_V2_LINK, {
        binary: process.execPath,
        args: ['-e', 'process.exit(0)'],
        approve: () => {},
      }),
    ).rejects.toThrow(/saw no awaiting_approval/);

    const session = await pairFakePhone(VALID_V2_LINK, {
      binary: process.execPath,
      args: [
        '-e',
        `
        process.stdin.once('data', () => {
          console.log(JSON.stringify({ type: 'awaiting_approval', digits: '123456' }));
          console.log(JSON.stringify({ type: 'welcomed', device: 'dev-1', host: { id: 'h-1', name: 'devbox' } }));
          process.exit(0);
        });
        `,
      ],
      approve: ({ digits }) => {
        expect(digits).toBe('123456');
      },
    });
    // Wait until the child has exited, then verify call() fails cleanly rather than EPIPE.
    await session.close();
    await expect(session.call('snapshot')).rejects.toThrow(/already closed/);
  });

  it('rejects cleanly when helper writes non-JSON stdout instead of crashing', async () => {
    await expect(
      pairFakePhone(VALID_V2_LINK, {
        binary: process.execPath,
        args: ['-e', 'console.log("not valid json"); setInterval(() => {}, 10000);'],
        approve: () => {},
      }),
    ).rejects.toThrow(/invalid JSON from test-phone/);
  });

  it('escalates close() to SIGTERM when a helper ignores stdin EOF', async () => {
    const session = await pairFakePhone(VALID_V2_LINK, {
      binary: process.execPath,
      args: [
        '-e',
        `
        process.stdin.once('data', () => {
          console.log(JSON.stringify({ type: 'awaiting_approval', digits: '654321' }));
          console.log(JSON.stringify({ type: 'welcomed', device: 'dev-2', host: { id: 'h-1', name: 'devbox' } }));
        });
        setInterval(() => {}, 10000);
        `,
      ],
      approve: () => {},
    });
    const started = Date.now();
    await session.close();
    expect(Date.now() - started).toBeLessThan(5000);
    expect(session.closed).not.toBeNull();
  });
});
