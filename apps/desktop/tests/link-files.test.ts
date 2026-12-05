import { beforeEach, expect, it, vi } from 'vitest';
import { setHostsForTest } from '../src/hosts';
import { linkFiles } from '../src/workspace';
import type { Thread } from '../src/types';

const thread = (id: string, cwd: string, patch: Partial<Thread> = {}) =>
  ({ id, cwd, ...patch }) as Thread;
const pane = thread('pane', '/Users/me/pane');
const remote = thread('remote', '/home/me/repo', { host: 'vm' });
const local = thread('local', '/Users/me/repo', { host: 'mac' });

beforeEach(() => setHostsForTest({ self: { id: 'mac', name: 'mac' } }));

it('resolves what a thread wrote from its workspace and host, and anything else from the pane thread', () => {
  const open = vi.fn();
  const threads = [pane, remote, local, thread('gone', '/gone', { deleted: true })];
  expect(linkFiles(threads, pane, 'remote', open)).toMatchObject({
    cwd: '/home/me/repo',
    host: 'vm',
  });
  expect(linkFiles(threads, pane, 'local', open)).toMatchObject({
    cwd: '/Users/me/repo',
    host: null,
  });
  // What you wrote, and what a thread no longer here wrote, resolve where the pane's thread works.
  for (const writer of ['user', 'gone', undefined])
    expect(linkFiles(threads, pane, writer, open)).toMatchObject({
      cwd: '/Users/me/pane',
      host: null,
    });
  linkFiles(threads, pane, 'remote', open).openDocument('notes.md');
  expect(open).toHaveBeenLastCalledWith('notes.md', remote);
  linkFiles(threads, pane, 'user', open).openDocument('notes.md');
  expect(open).toHaveBeenLastCalledWith('notes.md', pane);
});
