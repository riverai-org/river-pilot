import { beforeEach, expect, it } from 'vitest';
import { runsOn, setHostsForTest } from '../src/hosts';

beforeEach(() => {
  setHostsForTest({
    self: { id: 'mac', name: 'devbox' },
    hosts: [{ id: 'vm', name: 'devbox', state: 'connected' }],
    config: { defaultHost: 'devbox', hosts: [{ name: 'devbox', workspace: '', command: [] }] },
  });
});

it('tells a local thread from a peer thread when the machine and the peer share a name', () => {
  const local = { host: 'mac' };
  const legacyLocal = { host: undefined };
  const remote = { host: 'vm' };
  expect([local, legacyLocal, remote].map((thread) => runsOn(thread, 'devbox'))).toEqual([
    false,
    false,
    true,
  ]);
  expect([local, legacyLocal, remote].map((thread) => runsOn(thread, ''))).toEqual([
    true,
    true,
    false,
  ]);
});
