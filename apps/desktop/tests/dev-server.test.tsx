// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { devServerUrl, setOpenDevServers, useDevServerOpener } from '../src/devServer';
import { RunningCalls } from '../src/hooks';
import { Transcript } from '../src/ThreadChat';
import { dispatchBrowserTab } from '../src/linkActions';
import { clearToolOutputCache } from '../src/transcripts';
import type { Item, Thread } from '../src/types';

vi.mock('../src/linkActions', () => ({ dispatchBrowserTab: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

beforeEach(() => {
  localStorage.clear();
  vi.mocked(dispatchBrowserTab).mockClear();
  vi.mocked(invoke).mockReset();
  // The app answers that the agent runs here and the address answers.
  vi.mocked(invoke).mockResolvedValue(true);
  clearToolOutputCache();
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

/** `run` as a reread page carries it once it finished: its output left out, its size kept. */
function lean(id: string, exitCode = 0): Item {
  const { output, ...tool } = run(id, VITE, 'complete', exitCode).tool!;
  return { ...run(id, ''), tool: { ...tool, outputBytes: output!.length } };
}

const isOutputRead = (command: string, args: unknown) =>
  command === 'backend' && (args as { method: string }).method === 'tool_output';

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
  return Object.assign(render, { unmount: () => act(async () => root.unmount()) });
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

it('reads the output of a call a reread page finished without it, once, before opening', async () => {
  vi.mocked(invoke).mockImplementation(async (command, args) =>
    isOutputRead(command, args) ? { output: VITE } : true,
  );
  const reads = () =>
    vi.mocked(invoke).mock.calls.filter(([command, args]) => isOutputRead(command, args));
  const render = await mount();
  await render([run('a', '', 'running')]);
  await render([lean('a')]);
  expect(reads()).toEqual([
    ['backend', { method: 'tool_output', params: { threadId: 't', itemId: 'a' } }],
  ]);
  expect(dispatchBrowserTab).toHaveBeenCalledExactlyOnceWith('http://localhost:5175/', 't');
  // The same call read again, and a failed one, read nothing more.
  await render([lean('a'), run('b', '', 'running')]);
  await render([lean('a'), lean('b', 1)]);
  expect(reads()).toHaveLength(1);
});

it('opens nothing for a read that ends after its turn or thread, and still opens the next turn’s', async () => {
  const answers: ((value: unknown) => void)[] = [];
  vi.mocked(invoke).mockImplementation((command, args) =>
    isOutputRead(command, args)
      ? new Promise((resolve) => answers.push(resolve))
      : Promise.resolve(true),
  );
  const render = await mount();
  await render([run('late', '', 'running')]);
  await render([lean('late')]);
  await render([], 'idle');
  await act(async () => answers[0]({ output: VITE }));
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  // The next turn starts the same server again.
  await render([run('next', '', 'running')]);
  await render([run('next', VITE)]);
  expect(dispatchBrowserTab).toHaveBeenCalledExactlyOnceWith('http://localhost:5175/', 't');

  // Moving to another thread unmounts this one's transcript, or hands the opener the new thread.
  for (const leave of [
    (render: Awaited<ReturnType<typeof mount>>) => render.unmount(),
    (render: Awaited<ReturnType<typeof mount>>) => render([], 'running', 'other'),
  ]) {
    const left = await mount();
    await left([run('s', '', 'running')]);
    await left([lean('s')]);
    await leave(left);
    await act(async () => answers.at(-1)!({ output: VITE }));
    clearToolOutputCache();
  }
  expect(dispatchBrowserTab).toHaveBeenCalledTimes(1);
});

it('opens nothing when a finished call’s output cannot be read', async () => {
  const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
  vi.mocked(invoke).mockRejectedValue(new Error('no output'));
  const render = await mount();
  await render([run('x', '', 'running')]);
  await render([lean('x')]);
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  expect(debug).toHaveBeenCalled();
  debug.mockRestore();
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

it('opens a server whose call ends after the idle thread stopped listing it', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const render = (items: Item[], status: Thread['status'], running: string[] = []) =>
    act(async () =>
      root.render(
        <RunningCalls.Provider value={{ running: new Set(running), stop: () => Promise.resolve() }}>
          <Transcript
            items={items}
            cwd="/tmp"
            threadId="t"
            status={status}
            openDocument={vi.fn()}
            fail={vi.fn()}
            fork={vi.fn()}
          />
        </RunningCalls.Provider>,
      ),
    );
  await render([run('a', '', 'running')], 'running', ['a']);
  // The thread went idle and no longer lists the call before its end arrived:
  // the transcript shows it finished, but the server opens only on its real end.
  await render([run('a', '', 'running')], 'idle');
  expect(dispatchBrowserTab).not.toHaveBeenCalled();
  await render([run('a', VITE)], 'idle');
  expect(dispatchBrowserTab).toHaveBeenCalledExactlyOnceWith('http://localhost:5175/', 't');
  await act(async () => root.unmount());
});
