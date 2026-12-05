import { describe, expect, it } from 'vitest';
import { startFixtureServer } from '../scripts/fixture-server.mjs';

const start = (source: string, timeout = 1000) =>
  startFixtureServer(process.execPath, ['-e', source], { env: process.env, timeout });

describe('desktop fixture server lifecycle', () => {
  it('waits for the complete readiness line and stops the child', async () => {
    const server = await start(`
      process.stdout.write('123');
      setTimeout(() => process.stdout.write('45\\n'), 20);
      setInterval(() => {}, 1000);
    `);
    try {
      expect(server.port).toBe(12345);
      expect(() => process.kill(server.pid, 0)).not.toThrow();
    } finally {
      await server.stop();
    }
    expect(() => process.kill(server.pid, 0)).toThrow();
  });

  it('rejects malformed readiness rather than constructing a broken URL', async () => {
    await expect(
      start(`console.log('not a port'); setInterval(() => {}, 1000);`),
    ).rejects.toMatchObject({
      cause: expect.objectContaining({
        message: expect.stringContaining('Invalid fixture server port'),
      }),
    });
  });

  it('bounds readiness and cleans up a silent child', async () => {
    await expect(start('setInterval(() => {}, 1000)', 50)).rejects.toMatchObject({
      cause: expect.objectContaining({ message: expect.stringContaining('did not report a port') }),
    });
  });

  it('fails if the provider exits before announcing readiness', async () => {
    await expect(start('process.exit(7)')).rejects.toMatchObject({
      cause: expect.objectContaining({
        message: expect.stringContaining('exited before readiness: 7'),
      }),
    });
  });

  it('fails if the provider executable cannot start', async () => {
    await expect(
      startFixtureServer('/nonexistent/river-pilot-fixture-server', [], { env: process.env }),
    ).rejects.toThrow('Starting fixture server');
  });
});
