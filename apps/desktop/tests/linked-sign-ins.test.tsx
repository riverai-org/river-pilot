// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { type LinkedSignIns, readLinkedSignIns, useLinkedSignIns } from '../src/LinkedSignIns';
import { backend } from '../src/api';
import { report } from '../src/report';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ backend: vi.fn() }));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report: vi.fn(async () => {}),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

/** A read held until settled by hand. */
function held() {
  let settle!: (value: LinkedSignIns) => void;
  let fail!: (error: unknown) => void;
  const promise = new Promise<LinkedSignIns>((resolve, reject) => {
    settle = resolve;
    fail = reject;
  });
  return { promise, settle, fail };
}

const signedIn = (label: string): LinkedSignIns => ({
  vm: { example: { label, given: { kind: 'signed_in', at: 'now' } } },
});

let shown: LinkedSignIns = {};
let reload: () => Promise<void> = async () => {};

function Probe({ read }: { read: () => Promise<LinkedSignIns> }) {
  [shown, reload] = useLinkedSignIns(read);
  return null;
}

it('listens before its first read, and an older answer never replaces a newer one', async () => {
  const reads = [held(), held()];
  let asked = 0;
  const read = vi.fn(() => reads[asked++].promise);
  await act(async () => root.render(<Probe read={read} />));
  expect(vi.mocked(listen)).toHaveBeenCalledTimes(1);
  expect(vi.mocked(listen).mock.invocationCallOrder[0]).toBeLessThan(
    read.mock.invocationCallOrder[0],
  );
  // A reload (after a sign-out, say) is asked while the first read is out.
  let reloaded!: Promise<void>;
  await act(async () => {
    reloaded = reload();
  });
  // The newer answer lands first; the older one, later, is dropped.
  await act(async () => {
    reads[1].settle(signedIn('after'));
    await reloaded;
  });
  expect(shown).toEqual(signedIn('after'));
  await act(async () => {
    reads[0].settle(signedIn('before'));
    await reads[0].promise;
  });
  expect(shown).toEqual(signedIn('after'));
});

it('keeps what it showed when a read fails, and reports it', async () => {
  const reads = [held(), held()];
  let asked = 0;
  const read = vi.fn(() => reads[asked++].promise);
  await act(async () => root.render(<Probe read={read} />));
  await act(async () => {
    reads[0].settle(signedIn('shown'));
    await reads[0].promise;
  });
  let reloaded!: Promise<void>;
  await act(async () => {
    reloaded = reload();
  });
  const error = new Error('the daemon did not answer');
  await act(async () => {
    reads[1].fail(error);
    await reloaded;
  });
  expect(shown).toEqual(signedIn('shown'));
  expect(vi.mocked(report)).toHaveBeenCalledWith(error);
});

it('reads nothing, and reports nothing, from a daemon from before linked sign-ins', async () => {
  vi.mocked(backend).mockRejectedValueOnce(new Error('Unknown backend operation: linked_sign_ins'));
  await expect(readLinkedSignIns()).resolves.toEqual({});
  vi.mocked(backend).mockRejectedValueOnce(new Error('the daemon did not answer'));
  await expect(readLinkedSignIns()).rejects.toThrow('the daemon did not answer');
});

it('reads once it is listening, and reports a listener it could not set up', async () => {
  let registered!: (stop: () => void) => void;
  vi.mocked(listen).mockReturnValueOnce(
    new Promise((resolve) => {
      registered = resolve;
    }),
  );
  const read = vi.fn(async () => signedIn('read'));
  await act(async () => root.render(<Probe read={read} />));
  expect(read).not.toHaveBeenCalled();
  await act(async () => {
    registered(() => {});
  });
  expect(read).toHaveBeenCalledTimes(1);
  expect(shown).toEqual(signedIn('read'));
  // A listener that cannot be set up is reported.
  act(() => root.unmount());
  root = createRoot(container);
  const error = new Error('no events');
  vi.mocked(listen).mockReturnValueOnce(Promise.reject(error));
  await act(async () => root.render(<Probe read={read} />));
  expect(vi.mocked(report)).toHaveBeenCalledWith(error);
});
