import { createServer } from 'node:net';
import { expect, it } from 'vitest';
import { childPort, ephemeralStart } from '../scripts/test-port.mjs';

it('hands a child a free port the kernel never picks on its own', async () => {
  const start = ephemeralStart();
  expect(start).toBeGreaterThan(1024);
  for (let pick = 0; pick < 20; pick++) {
    const port = await childPort();
    expect(port).toBeGreaterThanOrEqual(1024);
    expect(port).toBeLessThan(start);
    const server = createServer();
    await new Promise<void>((resolve, reject) =>
      server.once('error', reject).listen(port, '127.0.0.1', () => resolve()),
    );
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
