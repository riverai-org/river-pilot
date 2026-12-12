import { expect, it } from 'vitest';
import {
  agentSimulatorActivity,
  agentSimulatorDevices,
  canonicalUdid,
  parseSimulatorActivity,
} from '../src/simulatorActivity';
import type { Item, Thread } from '../src/types';

const thread = (id: string, host?: string) => ({ id, host }) as Thread;
const call = (threadId: string, args: unknown, state: Item['state'] = 'running'): Item => ({
  id: `${threadId}-${JSON.stringify(args)}`,
  threadId,
  kind: 'tool',
  text: '',
  state,
  tool: { name: 'simulator', arguments: args },
});

it('names the devices running simulator calls of this daemon act on, canonically', () => {
  const udid = '6f1d3e52-8e3c-4c5d-9f00-abcdef012345';
  const threads = [thread('here', 'self'), thread('unnamed'), thread('there', 'peer')];
  const items: Item[] = [
    call('here', { action: 'tap', udid, x: 1, y: 2 }),
    call('unnamed', JSON.stringify({ action: 'boot', udid: 'android:Pixel_10' })),
    // A list names no device (even if a stray udid was passed); a finished call acts on nothing now.
    call('here', { action: 'list' }),
    call('here', { action: 'list', udid: 'android:Ignored' }),
    call('here', { action: 'tap', udid: 'android:Done' }, 'complete'),
    // A linked host's thread drives that host's devices, and an unknown thread's are unknown.
    call('there', { action: 'tap', udid: 'android:Elsewhere' }),
    call('gone', { action: 'tap', udid: 'android:Gone' }),
    call('here', 'not json'),
    { ...call('here', { udid: 'android:Shell' }), tool: { name: 'shell', arguments: {} } },
  ];
  expect(agentSimulatorDevices(items, threads, 'self')).toBe(
    `${udid.toUpperCase()}\nandroid:Pixel_10`.split('\n').sort().join('\n'),
  );
  expect(agentSimulatorDevices([], threads, 'self')).toBe('');
  expect(canonicalUdid('android:pixel')).toBe('android:pixel');
});

it('names an iOS device as the daemon does, whichever way its UUID is written', () => {
  const canonical = '6F1D3E52-8E3C-4C5D-9F00-ABCDEF012345';
  for (const written of [
    '6f1d3e52-8e3c-4c5d-9f00-abcdef012345',
    '6f1d3e528e3c4c5d9f00abcdef012345',
    '{6f1d3e52-8e3c-4c5d-9f00-abcdef012345}',
    'urn:uuid:6f1d3e52-8e3c-4c5d-9f00-abcdef012345',
    'URN:UUID:6F1D3E52-8E3C-4C5D-9F00-ABCDEF012345',
  ]) {
    expect(canonicalUdid(written), written).toBe(canonical);
  }
  // What is no UUID the daemon refuses; it stays as it was, upper case, and matches nothing.
  expect(canonicalUdid('booted')).toBe('BOOTED');
  expect(canonicalUdid('{6f1d3e528e3c4c5d9f00abcdef012345}')).toBe(
    '{6F1D3E528E3C4C5D9F00ABCDEF012345}',
  );
});

it('encodes and parses per-thread iOS and Android activity with stable primitive output', () => {
  const ios = '6f1d3e52-8e3c-4c5d-9f00-abcdef012345';
  const threads = [thread('thread-cross', 'self'), thread('thread-other', 'self')];
  const items: Item[] = [
    call('thread-cross', { action: 'tap', udid: ios, x: 10, y: 20 }),
    call('thread-cross', { action: 'screenshot', udid: 'android:Pixel_10' }),
    call('thread-cross', { action: 'inspect', udid: 'android:Pixel_10', diff: true }),
    call('thread-other', { action: 'release_a11y', udid: 'android:Fold' }),
    call('thread-other', { action: 'launch', udid: 'android:Fold', bundle_id: 'com.app' }),
    call('thread-cross', { action: 'list' }),
  ];
  const encoded = agentSimulatorActivity(items, threads, 'self');
  expect(encoded).toBe(agentSimulatorActivity([...items].reverse(), threads, 'self'));
  expect(parseSimulatorActivity(encoded)).toEqual([
    { udid: ios.toUpperCase(), threadId: 'thread-cross', action: 'tap' },
    { udid: 'android:Fold', threadId: 'thread-other', action: 'launch' },
    { udid: 'android:Fold', threadId: 'thread-other', action: 'release_a11y' },
    { udid: 'android:Pixel_10', threadId: 'thread-cross', action: 'inspect' },
    { udid: 'android:Pixel_10', threadId: 'thread-cross', action: 'screenshot' },
  ]);
  expect(parseSimulatorActivity('')).toEqual([]);
});
