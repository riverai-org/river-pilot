import { resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { startFixtureServer } from '../scripts/fixture-server.mjs';

const start = () =>
  startFixtureServer(process.execPath, [resolve('tests/fake-responses.mjs'), '0']);
const request = (url: string, method = 'GET', signal = AbortSignal.timeout(3000)) =>
  fetch(url, { method, signal });

describe('desktop provider gates', () => {
  it('serves Gemini model discovery with native query parameters', async () => {
    const server = await start();
    try {
      const response = await request(`http://127.0.0.1:${server.port}/v1beta/models?pageSize=1000`);
      expect(response.status).toBe(200);
      expect((await response.json()).models).toEqual([
        {
          name: 'models/gemini-4-argon',
          displayName: 'Gemini 4 Argon',
          supportedGenerationMethods: ['generateContent'],
        },
      ]);
    } finally {
      await server.stop();
    }
  });

  it('requires a waiting request and releases it exactly once', async () => {
    const server = await start();
    const url = `http://127.0.0.1:${server.port}/test/gates/release-test`;
    try {
      expect((await request(url, 'POST')).status).toBe(409);
      const waiting = request(url, 'PUT');
      await vi.waitFor(async () =>
        expect(await (await request(url)).json()).toEqual({ waiting: true }),
      );
      expect((await request(url, 'POST')).status).toBe(204);
      expect((await waiting).status).toBe(200);
      expect((await request(url, 'POST')).status).toBe(409);
      expect(await (await request(url)).json()).toEqual({ waiting: false });
    } finally {
      await server.stop();
    }
  });

  it('removes a gate when the waiting client disconnects', async () => {
    const server = await start();
    const url = `http://127.0.0.1:${server.port}/test/gates/cancel-test`;
    const controller = new AbortController();
    try {
      const waiting = request(
        url,
        'PUT',
        AbortSignal.any([controller.signal, AbortSignal.timeout(3000)]),
      ).catch((error: unknown) => error);
      await vi.waitFor(async () =>
        expect(await (await request(url)).json()).toEqual({ waiting: true }),
      );
      controller.abort();
      expect(await waiting).toBeInstanceOf(Error);
      await vi.waitFor(async () =>
        expect(await (await request(url)).json()).toEqual({ waiting: false }),
      );
      expect((await request(url, 'POST')).status).toBe(409);
    } finally {
      controller.abort();
      await server.stop();
    }
  });
});
