// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { DeviceOwnership, SimDevice } from '../src/SimulatorPane';
import {
  SidebarSimulators,
  SIMULATORS_CHANGED_EVENT,
  ThreadSimulators,
} from '../src/ThreadSimulators';

let daemonIsLocal = false;
let devices: SimDevice[] = [];
let owners: Record<string, DeviceOwnership> | null = null;

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => {
    if (command === 'simulator_is_local_daemon') return daemonIsLocal;
    if (command === 'simulator_devices') return devices;
    if (command === 'simulator_owners') return owners;
    return null;
  }),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  daemonIsLocal = false;
  devices = [];
  owners = null;
  vi.useFakeTimers();
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

const flush = async () => {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(10);
  });
};

it('shows the simulator icon with count, active tone, and tooltip on threads owning running simulators, and opens Simulator on click', async () => {
  daemonIsLocal = true;
  const iosUdid = '3E18E094-A7C0-4217-B565-9C384B09409A';
  const androidUdid = 'android:Pixel_10_API_36';
  devices = [
    { udid: iosUdid, name: 'iPhone 18 Pro', runtime: 'iOS 27.0', state: 'Booted' },
    { udid: androidUdid, name: 'Pixel 10 API 36', runtime: 'Android API 36', state: 'Booted' },
    { udid: 'OFF-1', name: 'iPhone Off', runtime: 'iOS 27.0', state: 'Shutdown' },
  ];
  owners = {
    [iosUdid]: { threadOwners: ['thread-dual'], bootedByPilot: true },
    [androidUdid]: { threadOwners: ['thread-dual'], bootedByPilot: true },
    'OFF-1': { threadOwners: ['thread-idle'], bootedByPilot: false },
  };
  const opened: string[] = [];

  await act(async () =>
    root.render(
      <SidebarSimulators
        agentActivity={`${androidUdid}\tthread-reviewer\tscreenshot`}
        openSimulator={(id) => opened.push(id)}
      >
        <div data-row="dual">
          <ThreadSimulators threadId="thread-dual" />
        </div>
        <div data-row="reviewer">
          <ThreadSimulators threadId="thread-reviewer" />
        </div>
        <div data-row="idle">
          <ThreadSimulators threadId="thread-idle" />
        </div>
      </SidebarSimulators>,
    ),
  );
  await flush();

  // Thread owning 2 booted sims shows count badge "2" and active dot while borrowed/used.
  const dualBtn = container.querySelector<HTMLButtonElement>(
    '[data-row="dual"] .thread-sim-button',
  )!;
  expect(dualBtn).not.toBeNull();
  expect(dualBtn.getAttribute('data-tooltip')).toBe(
    '2 running simulators · iPhone 18 Pro, Pixel 10 API 36 · Open Simulator',
  );
  expect(dualBtn.querySelector('.thread-sim-count')?.textContent).toBe('2');
  expect(dualBtn.querySelector('.thread-sim-icon')?.classList.contains('active')).toBe(true);

  // Reviewer thread actively borrowing Pixel 10 API 36 also shows an active indicator.
  const revBtn = container.querySelector<HTMLButtonElement>(
    '[data-row="reviewer"] .thread-sim-button',
  )!;
  expect(revBtn.getAttribute('data-tooltip')).toBe(
    'Pixel 10 API 36 · Using now (screenshot) · Open Simulator',
  );

  // Shutdown simulator shows no icon on thread-idle.
  expect(container.querySelector('[data-row="idle"] .thread-sims')).toBeNull();

  // Clicking the icon selects the thread and opens its Simulator view.
  await act(async () => dualBtn.click());
  expect(opened).toEqual(['thread-dual']);

  // Dispatching SIMULATORS_CHANGED_EVENT after releasing/shutting down updates immediately.
  devices = [{ udid: iosUdid, name: 'iPhone 18 Pro', runtime: 'iOS 27.0', state: 'Booted' }];
  owners = { [iosUdid]: { threadOwners: ['thread-dual'], bootedByPilot: true } };
  await act(async () => {
    window.dispatchEvent(new Event(SIMULATORS_CHANGED_EVENT));
    await vi.advanceTimersByTimeAsync(10);
  });
  expect(
    container.querySelector('[data-row="dual"] .thread-sim-button')?.getAttribute('data-tooltip'),
  ).toBe('iPhone 18 Pro (iOS) · Open Simulator');
  expect(container.querySelector('[data-row="dual"] .thread-sim-count')).toBeNull();
});

it('renders nothing when connected to a remote or unsupported daemon', async () => {
  daemonIsLocal = false;
  devices = [{ udid: 'A', name: 'iPhone A', runtime: 'iOS 27.0', state: 'Booted' }];
  owners = { A: { threadOwners: ['thread-a'], bootedByPilot: true } };

  await act(async () =>
    root.render(
      <SidebarSimulators openSimulator={() => {}}>
        <ThreadSimulators threadId="thread-a" />
      </SidebarSimulators>,
    ),
  );
  await flush();
  expect(container.querySelector('.thread-sims')).toBeNull();
});
