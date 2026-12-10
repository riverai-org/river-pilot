// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { devServerUrl, setOpenDevServers, useDevServerOpener } from '../src/devServer';
import { dispatchBrowserTab } from '../src/linkActions';
import type { Item, Thread } from '../src/types';

vi.mock('../src/linkActions', () => ({ dispatchBrowserTab: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

beforeEach(() => {
  localStorage.clear();
  vi.mocked(dispatchBrowserTab).mockClear();
  vi.mocked(invoke).mockReset();
  // The app answers that the agent runs here and the address answers.
  vi.mocked(invoke).mockResolvedValue(true);
});
afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

function run(id: string, output: string, state: Item['state'] = 'complete', exitCode = 0): Item {
  return {
    id,
    threadId: 't',
    kind: 'tool',
    text: '',
    state,
    tool: {
      name: 'bash',
      arguments: { command: 'npm run dev' },
      output: state === 'complete' ? output : undefined,
      exitCode: state === 'complete' ? exitCode : undefined,
    },
  };
}

const VITE =
  '\u001b[32m➜\u001b[39m  Local:   http://localhost:5175/\n➜  Network: http://192.168.1.4:5175/';

it('finds the loopback address a server announces', () => {
  expect(devServerUrl(run('a', VITE))).toBe('http://localhost:5175/');
  expect(devServerUrl(run('a', 'Listening on http://127.0.0.1:3000.'))).toBe(
    'http://127.0.0.1:3000/',
  );
  expect(
    devServerUrl(run('a', 'Serving HTTP on 0.0.0.0 port 8000 (http://0.0.0.0:8000/) ...')),
  ).toBe('http://localhost:8000/');
  expect(devServerUrl(run('a', 'Listening on http://[::1]:3000/'))).toBe('http://[::1]:3000/');
  expect(devServerUrl(run('a', 'Network: http://[fe80::1]:3000/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'ready at http://app.localhost:4000/docs'))).toBe(
    'http://app.localhost:4000/docs',
  );
});

it('reads the whole host name, never a loopback prefix of another', () => {
  expect(devServerUrl(run('a', 'Local: http://localhost.example.com:5175/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Local: http://localhost-app.example:5175/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Local: http://127.0.0.1.nip.io:3000/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Local: http://localhost@evil.example/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Local: http://localhost-app.localhost:5175/'))).toBe(
    'http://localhost-app.localhost:5175/',
  );
});

it('opens nothing for a mention, another machine, a failure or another tool', () => {
  expect(devServerUrl(run('a', '<!doctype html> fetched http://localhost:5175/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Local: https://example.com:5175/'))).toBeUndefined();
  expect(devServerUrl(run('a', 'Network: http://192.168.1.4:5175/'))).toBeUndefined();
  expect(devServerUrl(run('a', VITE, 'complete', 1))).toBeUndefined();
  expect(devServerUrl(run('a', VITE, 'running'))).toBeUndefined();
  const read = { ...run('a', VITE), tool: { name: 'read_file', arguments: {}, output: VITE } };
  expect(devServerUrl(read)).toBeUndefined();
});

function Opener(props: {
  host?: string;
  items: Item[];
  status: Thread['status'];
  threadId?: string;
}) {
  useDevServerOpener(props.threadId ?? 't', props.host, props.items, props.status);
  return null;
}

async function mount(host?: string) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const render = (items: Item[], status: Thread['status'] = 'running', threadId?: string) =>
    act(async () =>
      root.render(<Opener host={host} items={items} status={status} threadId={threadId} />),
    );
  return render;
}

it('opens a server once, when a call it saw start ends announcing it', async () => {
  const render = await mount();
  await render([run('a', '', 'running')]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  await render([run('a', VITE)]);
  expect(invoke).toHaveBeenCalledWith('dev_server_here', { url: 'http://localhost:5175/' });
  expect(dispatchBrowserTab).toHaveBeenCalledExactlyOnceWith('http://localhost:5175/', 't');
  // Reading the server's log again in the same turn opens nothing more.
  await render([run('a', VITE), run('b', '', 'running')]);
  await render([run('a', VITE), run('b', VITE)]);
  expect(dispatchBrowserTab).toHaveBeenCalledTimes(1);
  // Waiting on an approval is still the same turn.
  await render([run('a', VITE), run('b', VITE)], 'waiting');
  await render([run('a', VITE), run('b', VITE), run('w', '', 'running')], 'running');
  await render([run('a', VITE), run('b', VITE), run('w', VITE)]);
  expect(dispatchBrowserTab).toHaveBeenCalledTimes(1);
  // A later turn that starts it again opens it again.
  await render([run('a', VITE), run('b', VITE)], 'idle');
  await render([run('a', VITE), run('b', VITE), run('c', '', 'running')]);
  await render([run('a', VITE), run('b', VITE), run('c', VITE)]);
  expect(dispatchBrowserTab).toHaveBeenCalledTimes(2);
});

it('never opens history, a remote thread’s server, or when turned off', async () => {
  const render = await mount();
  await render([run('a', VITE)]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();

  setOpenDevServers(false);
  await render([run('a', VITE), run('b', '', 'running')]);
  await render([run('a', VITE), run('b', VITE)]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  setOpenDevServers(true);

  const remote = await mount('devbox');
  await remote([run('c', '', 'running')]);
  await remote([run('c', VITE)]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
});

it('opens nothing the app says is not here or no longer answers, and asks again later', async () => {
  vi.mocked(invoke).mockResolvedValueOnce(false);
  const render = await mount();
  await render([run('a', '', 'running')]);
  await render([run('a', VITE)]);
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  // The server the shell stopped is started again, and this time it stays up.
  await render([run('a', VITE), run('b', '', 'running')]);
  await render([run('a', VITE), run('b', VITE)]);
  expect(dispatchBrowserTab).toHaveBeenCalledExactlyOnceWith('http://localhost:5175/', 't');
});

it('sends a failed check to the debug log and opens nothing', async () => {
  const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
  vi.mocked(invoke).mockRejectedValueOnce(new Error('no app'));
  const render = await mount();
  await render([run('a', '', 'running')]);
  await render([run('a', VITE)]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  expect(debug).toHaveBeenCalled();
  debug.mockRestore();
});
