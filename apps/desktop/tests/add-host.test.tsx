// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { AddHost, HOST_INSTALL_EVENT, type HostStep } from '../src/AddHost';
import { backend } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { HostsSettings } from '../src/HostsSettings';

const handlers = new Map<string, (event: { payload: unknown }) => void>();
// While set, a listener is registered only once the test opens this gate.
let listenGate: Promise<void> | undefined;
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    await listenGate;
    handlers.set(name, handler);
    return () => handlers.delete(name);
  }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock('../src/api', () => ({ backend: vi.fn(), act: vi.fn() }));

interface Call {
  method: string;
  params: Record<string, unknown>;
  resolve(value: unknown): void;
  reject(error: unknown): void;
}

let container: HTMLDivElement;
let root: Root;
let calls: Call[];
const close = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  calls = [];
  vi.mocked(backend).mockImplementation(
    (method: string, params: object) =>
      new Promise((resolve, reject) => {
        // The list reloads at once; every other call waits on the test.
        if (method === 'hosts' || method === 'ssh_hosts' || method === 'linked_sign_ins')
          return resolve({ hosts: [] });
        calls.push({ method, params: params as Record<string, unknown>, resolve, reject });
      }) as never,
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  listenGate = undefined;
  act(() => root.unmount());
  container.remove();
  handlers.clear();
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

/** The methods called so far, in order. */
const methods = () => calls.map((call) => call.method);

/** The call to `method` waiting for its answer. */
function waiting(method: string): Call {
  const call = calls.findLast((entry) => entry.method === method);
  if (!call) throw new Error(`${method} was not called; calls: ${methods().join(', ')}`);
  return call;
}

async function answer(method: string, value: unknown) {
  await act(async () => waiting(method).resolve(value));
}

async function refuse(method: string, error: string) {
  await act(async () => waiting(method).reject(error));
}

async function show(method: string, steps: HostStep[]) {
  const id = waiting(method).params.id;
  await act(async () => handlers.get(HOST_INSTALL_EVENT)!({ payload: { id, host: 'box', steps } }));
}

function button(name: string): HTMLButtonElement {
  const found = [...container.ownerDocument.querySelectorAll('button')].find(
    (entry) => entry.textContent === name,
  );
  if (!found) throw new Error(`no ${name} button in: ${container.textContent}`);
  return found;
}

const buttons = () =>
  [...container.ownerDocument.querySelectorAll('.add-host-foot button')].map(
    (entry) => entry.textContent,
  );

const text = () => container.textContent ?? '';

async function open(props: { update?: boolean } = {}) {
  await act(async () =>
    root.render(<AddHost host="box" workspace="/home/ada" close={close} {...props} />),
  );
}

const connecting = (state: HostStep['state'], extra: Partial<HostStep> = {}): HostStep => ({
  label: 'Connecting to box',
  state,
  ...extra,
});

it('checks the host first, and installs only on the click, showing each step', async () => {
  await open();
  expect(methods()).toEqual(['host_check']);
  expect(waiting('host_check').params).toEqual({ host: 'box', id: expect.any(String) });
  expect(text()).toContain('Checking box over ssh for River Pilot…');
  await show('host_check', [connecting('running', { detail: 'checking its platform' })]);
  expect(text()).toContain('1/1Connecting to box');
  expect(text()).toContain('checking its platform');

  await answer('host_check', {
    riverPilot: 'missing',
    platform: 'linux-x86_64',
    build: 'abc',
    installed: null,
    steps: [
      connecting('done', { summary: 'box runs linux-x86_64; river-pilot-daemon abc is new there' }),
    ],
  });
  expect(text()).toContain('River Pilot isn’t installed on box.');
  expect(text()).toContain(
    'Installing uploads the River Pilot daemon to box, starts it as a service, and keeps any settings already there.',
  );
  expect(buttons()).toEqual(['Cancel', 'Add anyway', 'Install River Pilot on box']);
  expect(methods()).toEqual(['host_check']);

  await act(async () => button('Install River Pilot on box').click());
  expect(methods()).toEqual(['host_check', 'host_install']);
  const install = waiting('host_install').params;
  expect(install).toEqual({ host: 'box', id: expect.any(String) });
  expect(install.id).not.toEqual(waiting('host_check').params.id);
  await show('host_install', [
    connecting('done', {
      summary: 'box runs linux-x86_64; river-pilot-daemon abc is new there',
      millis: 1400,
    }),
    {
      label: 'Uploading river-pilot-daemon to box',
      state: 'running',
      sent: 12 * 1024 * 1024,
      size: 25 * 1024 * 1024,
    },
    { label: 'Starting river-pilot-daemon on box', state: 'pending' },
  ]);
  const steps = [...container.querySelectorAll('.host-step')].map((step) => step.textContent);
  expect(steps).toEqual([
    '✓1/3box runs linux-x86_64; river-pilot-daemon abc is new there1.4s',
    '2/3Uploading river-pilot-daemon to box12.0 MiB of 25.0 MiB',
    '○3/3Starting river-pilot-daemon on box',
  ]);
  expect(container.querySelector<HTMLProgressElement>('progress')?.value).toBe(12 * 1024 * 1024);
  // While it uploads the host is untouched, so the install may be canceled.
  expect(container.querySelector<HTMLButtonElement>('.add-host-close')?.disabled).toBe(false);
  expect(buttons()).toEqual(['Cancel']);
  expect(text()).toContain('Installing…');
  expect(methods()).not.toContain('add_host');

  await answer('host_install', { build: 'abc' });
  // Once River Pilot runs there, the host is added, and its link signs it in as any host's does.
  expect(waiting('add_host').params).toEqual({ name: 'box', workspace: '/home/ada', command: [] });
  await answer('add_host', {});
  expect(text()).toContain('River Pilot is running on box. It is added to your hosts and links now.');
  await act(async () => button('Done').click());
  expect(close).toHaveBeenCalledWith(true);
});

it('offers an update to a host that runs another build', async () => {
  await open();
  await answer('host_check', {
    riverPilot: 'old',
    platform: 'linux-x86_64',
    build: 'abc',
    installed: 'def',
  });
  expect(text()).toContain('box runs another River Pilot build than this computer.');
  expect(text()).toContain('Updating uploads the River Pilot daemon to box');
  expect(buttons()).toEqual(['Cancel', 'Add without updating', 'Update River Pilot on box']);
  await act(async () => button('Add without updating').click());
  expect(methods()).toEqual(['host_check', 'add_host']);
  await answer('add_host', {});
  expect(close).toHaveBeenCalledWith(true);
});

it('adds a host that runs this computer’s River Pilot at once', async () => {
  await open();
  await answer('host_check', {
    riverPilot: 'current',
    platform: 'linux-x86_64',
    build: 'abc',
    installed: 'abc',
  });
  expect(methods()).toEqual(['host_check', 'add_host']);
  await answer('add_host', {});
  expect(close).toHaveBeenCalledWith(true);
});

it('shows why a host could not be checked, adding nothing unless asked', async () => {
  await open();
  await refuse(
    'host_check',
    'a script on box failed (exit status: 255): ssh: Could not resolve hostname box',
  );
  expect(text()).toContain('Couldn’t check box');
  expect(container.querySelector('.add-host-error pre')?.textContent).toBe(
    'a script on box failed (exit status: 255): ssh: Could not resolve hostname box',
  );
  expect(buttons()).toEqual(['Cancel', 'Add anyway', 'Retry']);
  expect(methods()).toEqual(['host_check']);

  await act(async () => button('Retry').click());
  expect(methods()).toEqual(['host_check', 'host_check']);
  await refuse('host_check', 'ssh: connect to host box port 22: Connection refused');
  await act(async () => button('Cancel').click());
  expect(close).toHaveBeenCalledWith(false);
  expect(methods()).not.toContain('add_host');
});

it('adds a host it could not check when the person chooses Add anyway', async () => {
  await open();
  await refuse('host_check', 'ssh: connect to host box port 22: Connection refused');
  await act(async () => button('Add anyway').click());
  expect(waiting('add_host').params).toEqual({ name: 'box', workspace: '/home/ada', command: [] });
  await answer('add_host', {});
  expect(close).toHaveBeenCalledWith(true);
});

it('shows a failed install’s own error with Retry, and never adds the host half-way', async () => {
  await open();
  await answer('host_check', { riverPilot: 'missing', platform: 'linux-x86_64', build: 'abc' });
  await act(async () => button('Install River Pilot on box').click());
  await show('host_install', [
    connecting('done', { summary: 'box runs linux-x86_64; river-pilot-daemon abc is new there' }),
    {
      label: 'Uploading river-pilot-daemon to box',
      state: 'failed',
      summary: 'Uploading river-pilot-daemon to box failed',
    },
    { label: 'Starting river-pilot-daemon on box', state: 'pending' },
  ]);
  await refuse(
    'host_install',
    'uploading river-pilot-daemon to box: upload truncated: 4096 of 26214400 bytes',
  );
  expect(text()).toContain('Couldn’t install River Pilot on box');
  expect(container.querySelector('.add-host-error pre')?.textContent).toBe(
    'uploading river-pilot-daemon to box: upload truncated: 4096 of 26214400 bytes',
  );
  expect(container.querySelector('.host-step.failed')?.textContent).toContain(
    'Uploading river-pilot-daemon to box failed',
  );
  expect(buttons()).toEqual(['Cancel', 'Add anyway', 'Retry']);
  expect(methods()).toEqual(['host_check', 'host_install']);

  await act(async () => button('Retry').click());
  expect(methods()).toEqual(['host_check', 'host_install', 'host_install']);
  await refuse('host_install', 'still failing');
  await act(async () => button('Cancel').click());
  expect(close).toHaveBeenCalledWith(false);
  expect(methods()).not.toContain('add_host');
});

it('waits for a Tailscale SSH sign-in as a step of its own, opening it once', async () => {
  await open();
  const url = 'https://login.tailscale.com/a/abc123';
  await show('host_check', [
    connecting('running', { check: url, detail: 'waiting for Tailscale SSH check' }),
  ]);
  expect(container.querySelector('.host-step-sign-in')?.textContent).toBe(
    'Waiting for sign-inbox uses Tailscale SSH, which asks you to approve this connection in your browser.Open sign-in page',
  );
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(url);
  // The same check again opens nothing more; the button opens it on request.
  await show('host_check', [connecting('running', { check: url })]);
  expect(openUrl).toHaveBeenCalledTimes(1);
  await act(async () => button('Open sign-in page').click());
  expect(openUrl).toHaveBeenCalledTimes(2);
  await show('host_check', [connecting('done', { summary: 'box runs linux-x86_64' })]);
  expect(container.querySelector('.host-step-sign-in')).toBeNull();
});

it('stops a check the person cancels, and ignores steps of an operation it no longer follows', async () => {
  await open();
  const id = waiting('host_check').params.id;
  await act(async () => button('Cancel').click());
  // The check it started, by its id: a late cancel stops no later check.
  expect(waiting('host_install_cancel').params).toEqual({ host: 'box', id });
  expect(close).toHaveBeenCalledWith(false);
  // The canceled check's last steps, arriving late, show nothing.
  await act(async () =>
    handlers.get(HOST_INSTALL_EVENT)!({
      payload: { id, host: 'box', steps: [connecting('failed', { summary: 'canceled' })] },
    }),
  );
  expect(container.querySelector('.host-step')).toBeNull();
});

it('stops an install the person cancels while it uploads, and holds it once it starts the daemon', async () => {
  await open();
  await answer('host_check', { riverPilot: 'missing', platform: 'linux-x86_64', build: 'abc' });
  await act(async () => button('Install River Pilot on box').click());
  const id = waiting('host_install').params.id;
  const uploading: HostStep = { label: 'Uploading river-pilot-daemon to box', state: 'running' };
  const starting: HostStep = { label: 'Starting river-pilot-daemon on box', state: 'pending' };
  await show('host_install', [
    connecting('done'),
    { ...uploading, state: 'done' },
    { ...starting, state: 'running' },
  ]);
  // Starting the daemon changes the host: no Cancel, and the sheet stays.
  expect(buttons()).not.toContain('Cancel');
  expect(
    container.ownerDocument.querySelector<HTMLButtonElement>('.add-host-close')?.disabled,
  ).toBe(true);
  // While it uploads, the host is untouched: Cancel stops it, by its id.
  await show('host_install', [connecting('done'), uploading, starting]);
  expect(
    container.ownerDocument.querySelector<HTMLButtonElement>('.add-host-close')?.disabled,
  ).toBe(false);
  await act(async () => button('Cancel').click());
  expect(waiting('host_install_cancel').params).toEqual({ host: 'box', id });
  expect(close).toHaveBeenCalledWith(false);
  expect(methods()).not.toContain('add_host');
});

it('adds the host as before when the daemon predates the check', async () => {
  await open();
  await refuse('host_check', 'Unknown backend operation: host_check');
  expect(methods()).toEqual(['host_check', 'add_host']);
  await answer('add_host', {});
  expect(close).toHaveBeenCalledWith(true);
});

it('updates an existing host’s River Pilot straight away and reconnects it', async () => {
  await open({ update: true });
  expect(methods()).toEqual(['host_install']);
  expect(text()).toContain('Update River Pilot on box');
  await answer('host_install', { build: 'abc' });
  expect(waiting('reconnect_host').params).toEqual({ host: 'box' });
  await answer('reconnect_host', {});
  expect(text()).toContain('River Pilot is running on box. River Pilot reconnects to it now.');
  expect(methods()).not.toContain('add_host');
});

it('opens the sheet from Add host, and offers Update River Pilot where a host needs one', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        name: 'vm-old',
        state: 'incompatible',
        error:
          'vm-old runs a river-pilot-daemon from before hosts (daemon 0123); update it with `river-pilot daemon install vm-old` and reconnect',
      },
    ],
    config: { defaultHost: '', hosts: [{ name: 'vm-old', workspace: '', command: [] }] },
  });
  await act(async () => root.render(<HostsSettings fail={vi.fn()} setAccess={vi.fn()} />));
  const row = [...container.querySelectorAll('tr')].find((entry) =>
    entry.textContent?.includes('vm-old'),
  )!;
  expect(row.textContent).toContain('needs an update');
  await act(async () => button('Update River Pilot').click());
  expect(waiting('host_install').params).toEqual({ host: 'vm-old', id: expect.any(String) });
  expect(container.ownerDocument.querySelector('#add-host-title')?.textContent).toBe(
    'Update River Pilot on vm-old',
  );

  await act(async () => root.render(<></>));
  calls = [];
  await act(async () => root.render(<HostsSettings fail={vi.fn()} setAccess={vi.fn()} />));
  const input = container.querySelector<HTMLInputElement>('input[aria-label="Host"]')!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(input, 'devbox');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => button('Add host').click());
  // Nothing is added yet: the sheet checks the host first.
  expect(methods()).toEqual(['host_check']);
  expect(waiting('host_check').params).toEqual({ host: 'devbox', id: expect.any(String) });
  expect(container.ownerDocument.querySelector('#add-host-title')?.textContent).toBe('Add devbox');
});

it('starts the check only once it hears the check’s events', async () => {
  let open: () => void = () => {};
  listenGate = new Promise((resolve) => (open = resolve));
  await act(async () => root.render(<AddHost host="box" workspace="" close={close} />));
  // The sheet shows the check under way at once, and starts it once it listens.
  expect(text()).toContain('Checking box over ssh for River Pilot…');
  expect(methods()).toEqual([]);
  await act(async () => open());
  expect(methods()).toEqual(['host_check']);
  const url = 'https://login.tailscale.com/a/first';
  await show('host_check', [connecting('running', { check: url })]);
  expect(openUrl).toHaveBeenCalledExactlyOnceWith(url);
});

it('keeps an operation’s answer over its events that arrive after it', async () => {
  await open({ update: true });
  const id = waiting('host_install').params.id;
  const done: HostStep[] = [
    connecting('done', { summary: 'box runs linux-x86_64' }),
    { label: 'Uploading river-pilot-daemon to box', state: 'done', summary: 'Uploaded' },
    { label: 'Starting river-pilot-daemon on box', state: 'done', summary: 'Running' },
  ];
  await answer('host_install', { build: 'abc', steps: done });
  await answer('reconnect_host', {});
  expect(text()).toContain('River Pilot is running on box.');
  // Events travel apart from answers: one the answer overtook changes nothing.
  await act(async () =>
    handlers.get(HOST_INSTALL_EVENT)!({
      payload: {
        id,
        host: 'box',
        steps: [connecting('running', { check: 'https://login.tailscale.com/a/stale' })],
      },
    }),
  );
  expect([...container.querySelectorAll('.host-step')].map((step) => step.className)).toEqual([
    'host-step done',
    'host-step done',
    'host-step done',
  ]);
  expect(container.querySelector('.host-step-sign-in')).toBeNull();
  expect(openUrl).not.toHaveBeenCalled();
});

it('ends the step under way when a failure answers before its last event', async () => {
  await open();
  const id = waiting('host_check').params.id;
  const url = 'https://login.tailscale.com/a/pending';
  await show('host_check', [connecting('running', { check: url })]);
  expect(container.querySelector('.host-step-sign-in')).not.toBeNull();
  await refuse(
    'host_check',
    `ssh to box did not finish within 300s while waiting for the Tailscale SSH check at ${url}`,
  );
  expect([...container.querySelectorAll('.host-step')].map((step) => step.textContent)).toEqual([
    '✗1/1Connecting to box failed',
  ]);
  expect(container.querySelector('.host-step-sign-in')).toBeNull();
  // The event that ended the step, arriving after the answer, changes nothing.
  await act(async () =>
    handlers.get(HOST_INSTALL_EVENT)!({
      payload: { id, host: 'box', steps: [connecting('running', { check: url })] },
    }),
  );
  expect(container.querySelector('.host-step-sign-in')).toBeNull();
  expect(buttons()).toEqual(['Cancel', 'Add anyway', 'Retry']);
});
