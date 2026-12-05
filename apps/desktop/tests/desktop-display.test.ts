import { EventEmitter } from 'node:events';
import { spawn } from 'node:child_process';
import { PassThrough } from 'node:stream';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ownDisplay } from '../scripts/desktop-display.mjs';

vi.mock('node:child_process', async (original) => ({
  ...(await original<typeof import('node:child_process')>()),
  spawn: vi.fn(),
}));

const platform = process.platform;

function fakeXvfb() {
  const fd = new PassThrough();
  const stderr = new PassThrough();
  const xvfb = Object.assign(new EventEmitter(), {
    kill: vi.fn(),
    stderr,
    stdio: [null, null, stderr, fd],
  });
  vi.mocked(spawn).mockReturnValueOnce(xvfb as unknown as ReturnType<typeof spawn>);
  return { xvfb, fd, stderr };
}

beforeEach(() => {
  vi.clearAllMocks();
  Object.defineProperty(process, 'platform', { value: 'linux' });
});

afterEach(() => {
  Object.defineProperty(process, 'platform', { value: platform });
  vi.restoreAllMocks();
});

it('starts an Xvfb that names a free display itself, and stops it', async () => {
  const { xvfb, fd } = fakeXvfb();
  const pending = ownDisplay();
  fd.write('7');
  fd.write('3\n');
  fd.end();

  const screen = await pending;

  expect(screen?.display).toBe(':73');
  expect(spawn).toHaveBeenCalledWith(
    'Xvfb',
    ['-displayfd', '3', '-screen', '0', '1280x1024x24', '-nolisten', 'tcp'],
    expect.objectContaining({ stdio: ['ignore', 'ignore', 'pipe', 'pipe'] }),
  );
  await new Promise((settle) => setImmediate(settle));
  expect(xvfb.kill).not.toHaveBeenCalled();
  screen?.stop();
  expect(xvfb.kill).toHaveBeenCalledWith('SIGTERM');
  xvfb.emit('close', null, 'SIGTERM');
});

it('keeps the inherited display where Xvfb is not installed', async () => {
  const { xvfb } = fakeXvfb();
  const pending = ownDisplay();
  xvfb.emit('error', Object.assign(new Error('spawn Xvfb ENOENT'), { code: 'ENOENT' }));

  await expect(pending).resolves.toBeUndefined();
});

it('fails with what Xvfb printed when it exits before naming a display', async () => {
  const { xvfb, stderr } = fakeXvfb();
  const pending = ownDisplay();
  stderr.write('(EE) Fatal server error:\n(EE) no screens found\n');
  await new Promise((settle) => setImmediate(settle));
  xvfb.emit('close', 1, null);

  await expect(pending).rejects.toThrow(
    'Xvfb exited (1) before naming its display: (EE) Fatal server error:\n(EE) no screens found',
  );
});

it('ends an Xvfb that closes its display descriptor without naming a display', async () => {
  const { xvfb, fd } = fakeXvfb();
  const pending = ownDisplay();
  fd.end();
  await vi.waitFor(() => expect(xvfb.kill).toHaveBeenCalledWith('SIGTERM'));
  xvfb.emit('close', null, 'SIGTERM');

  await expect(pending).rejects.toThrow(
    'Xvfb closed its display descriptor without naming a display',
  );
});

it('ends its Xvfbs, then itself, when the runner is ended by a signal', async () => {
  const before = process.listenerCount('SIGTERM');
  const { xvfb, fd } = fakeXvfb();
  const pending = ownDisplay();
  fd.write('5\n');
  await pending;
  expect(process.listenerCount('SIGTERM')).toBe(before + 1);
  const onSignal = process.listeners('SIGTERM').at(-1) as (signal: string) => void;
  const kill = vi.spyOn(process, 'kill').mockImplementation(() => true);

  onSignal('SIGTERM');

  expect(xvfb.kill).toHaveBeenCalledWith('SIGTERM');
  expect(kill).toHaveBeenCalledWith(process.pid, 'SIGTERM');
  expect(process.listenerCount('SIGTERM')).toBe(before);
  xvfb.emit('close', null, 'SIGTERM');
});

it('leaves the runner’s signals alone once its displays have ended', async () => {
  const before = process.listenerCount('SIGINT');
  const { xvfb, fd } = fakeXvfb();
  const pending = ownDisplay();
  fd.write('6\n');
  const screen = await pending;
  expect(process.listenerCount('SIGINT')).toBe(before + 1);

  screen?.stop();
  xvfb.emit('close', null, 'SIGTERM');

  expect(process.listenerCount('SIGINT')).toBe(before);
});

it('starts nothing off Linux', async () => {
  Object.defineProperty(process, 'platform', { value: 'darwin' });

  await expect(ownDisplay()).resolves.toBeUndefined();
  expect(spawn).not.toHaveBeenCalled();
});
