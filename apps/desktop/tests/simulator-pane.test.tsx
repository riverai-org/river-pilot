// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { InstantTooltip } from '../src/InstantTooltip';
import { send } from '../src/keys';
import {
  firstDevice,
  orderDevices,
  poseOf,
  screenCorners,
  SimulatorPane,
  toPoints,
  type ConsentState,
  type DeviceOwnership,
  type SimDevice,
} from '../src/SimulatorPane';
import type { Thread, Warp } from '../src/types';

const calls: { command: string; args: Record<string, unknown> }[] = [];
let devices: SimDevice[] = [];
let failList = false;
// While set, the next input waits on it: a slow device answer.
let slowInput: Promise<void> | undefined;
// While set, the device has not taken input yet: the connect waits on it.
let slowConnect: Promise<void> | undefined;
// While set, inputs fail with it: what a closed session answers.
let inputError: Error | undefined;
// What the connect answers: false for a device whose Xcode has no input service.
let takesInput = true;
// Counts the sessions the window opened, as its generations.
let opens = 0;
// The frames channel of the session opened last.
let lastChannel: { onmessage: (frame: ArrayBuffer) => void } | undefined;
// While set, an open waits on it: a device slow to stream.
let slowOpen: Promise<void> | undefined;
// While set, a boot waits on it: a device slow to start.
let slowBoot: Promise<void> | undefined;
// What saving a screenshot answers: the path, or the error it fails with.
let saved: string | Error = '/Users/me/Desktop/Simulator-iPhone-20261201-101500.jpg';
// While set, every rotation waits on it: `devicectl` slow to answer.
let slowRotate: Promise<void> | undefined;
// While set, a shutdown waits on it; what it fails with, if anything.
let slowShutdown: Promise<void> | undefined;
let shutdownError: Error | undefined;
// Whether the window's daemon is on this computer.
let daemonIsLocal = false;
let localDaemonError: Error | undefined;
// Daemon-owned consent state for the active device; undefined simulates an older/remote daemon.
let consentState: ConsentState | undefined;
let consentError: Error | undefined;
let consentStateHandler: ((udid: string) => Promise<ConsentState | null>) | undefined;
let setConsentHandler: ((udid: string, allowed: boolean) => Promise<ConsentState>) | undefined;
let ownersState: Record<string, DeviceOwnership> | undefined;
let openHandler:
  | ((args: Record<string, unknown>, generation: number) => Promise<object>)
  | undefined;

type ScreenListener = (event: { payload: { generation: number; screen: object } }) => void;
/** The host's `simulator-screen` listeners. */
const screenListeners = vi.hoisted(() => new Set<ScreenListener>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: ScreenListener) => {
    if (name !== 'simulator-screen') return () => {};
    screenListeners.add(callback);
    return () => screenListeners.delete(callback);
  }),
}));
/** The host saying the session of `generation` shows `screen` now. */
const screenChanged = (generation: number, screen: object) =>
  act(async () => {
    for (const listener of screenListeners) listener({ payload: { generation, screen } });
  });

/** The cover and the inner display of an iPhone Duo, as a fold to an angle shows them. */
const COVER = { widthPx: 1398, heightPx: 2034, scale: 3, widthPt: 466, heightPt: 678 };
const INNER = { widthPx: 2853, heightPx: 2007, scale: 3, widthPt: 951, heightPt: 669 };

vi.mock('@tauri-apps/api/core', () => ({
  Channel: class {
    onmessage: (frame: ArrayBuffer) => void = () => {};
  },
  invoke: vi.fn(async (command: string, args: Record<string, unknown> = {}) => {
    calls.push({ command, args });
    if (command === 'simulator_devices') {
      if (failList) throw new Error('CoreSimulator could not be loaded');
      return devices;
    }
    if (command === 'simulator_boot') {
      if (slowBoot) await slowBoot;
      devices = devices.map((device) =>
        device.udid === args.udid ? { ...device, state: 'Booted' } : device,
      );
      if (typeof args.threadId === 'string' && args.threadId) {
        const key = String(args.udid).startsWith('android:')
          ? String(args.udid)
          : String(args.udid).toUpperCase();
        ownersState = {
          ...(ownersState ?? {}),
          [key]: { threadOwners: [args.threadId], bootedByPilot: true },
        };
      }
      return null;
    }
    if (command === 'simulator_open') {
      opens += 1;
      const generation = opens;
      lastChannel = args.frames as { onmessage: (frame: ArrayBuffer) => void } | undefined;
      if (openHandler) return openHandler(args, generation);
      if (slowOpen) await slowOpen;
      return {
        widthPx: 1206,
        heightPx: 2622,
        scale: 3,
        widthPt: 402,
        heightPt: 874,
        generation,
      };
    }
    if (command === 'simulator_fold') {
      const angle =
        typeof args.angle === 'number'
          ? args.angle
          : ({ closed: 0, half_open: 110, open: 180 } as Record<string, number>)[
              args.pose as string
            ];
      return { angle, screen: angle <= 36 ? COVER : INNER };
    }
    if (command === 'simulator_save_screenshot') {
      if (saved instanceof Error) throw saved;
      return saved;
    }
    if (command === 'simulator_connect_input') {
      if (slowConnect) await slowConnect;
      return takesInput;
    }
    if (command === 'simulator_is_local_daemon') {
      if (localDaemonError) throw localDaemonError;
      return daemonIsLocal;
    }
    if (command === 'simulator_consent_state') {
      if (consentStateHandler) return consentStateHandler(String(args.udid));
      return consentState ?? null;
    }
    if (command === 'simulator_set_consent') {
      if (setConsentHandler) return setConsentHandler(String(args.udid), Boolean(args.allowed));
      if (consentError) throw consentError;
      consentState = {
        agentToolsEnabled: consentState?.agentToolsEnabled ?? true,
        deviceAllowed: Boolean(args.allowed),
      };
      return consentState;
    }
    if (command === 'simulator_set_agent_enabled') {
      if (consentError) throw consentError;
      consentState = {
        ...consentState,
        agentToolsEnabled: Boolean(args.enabled),
        deviceAllowed: consentState?.deviceAllowed ?? false,
      };
      return consentState;
    }
    if (command === 'simulator_set_isolation') {
      if (consentError) throw consentError;
      const mode = args.isolated ? 'isolated' : 'shared';
      consentState = {
        agentToolsEnabled: consentState?.agentToolsEnabled ?? true,
        deviceAllowed: consentState?.deviceAllowed ?? false,
        isolationMode: mode,
        deviceIsolated: mode === 'isolated' && !consentState?.deviceSharedOverride,
        deviceSharedOverride: consentState?.deviceSharedOverride ?? false,
      };
      return consentState;
    }
    if (command === 'simulator_set_device_shared') {
      if (consentError) throw consentError;
      const shared = Boolean(args.shared);
      const mode = consentState?.isolationMode ?? 'isolated';
      consentState = {
        agentToolsEnabled: consentState?.agentToolsEnabled ?? true,
        deviceAllowed: consentState?.deviceAllowed ?? false,
        isolationMode: mode,
        deviceIsolated: mode === 'isolated' && !shared,
        deviceSharedOverride: shared,
      };
      return consentState;
    }
    if (command === 'simulator_owners') {
      return ownersState ?? null;
    }
    if (command === 'simulator_release_thread') {
      const key = String(args.udid).startsWith('android:')
        ? String(args.udid)
        : String(args.udid).toUpperCase();
      if (ownersState?.[key]) {
        const remaining =
          typeof args.threadId === 'string' && args.threadId
            ? ownersState[key].threadOwners.filter((id) => id !== args.threadId)
            : [];
        ownersState = {
          ...ownersState,
          [key]: { ...ownersState[key], threadOwners: remaining },
        };
      }
      return null;
    }
    if (command === 'simulator_claim_thread') {
      const key = String(args.udid).startsWith('android:')
        ? String(args.udid)
        : String(args.udid).toUpperCase();
      ownersState = {
        ...(ownersState ?? {}),
        [key]: {
          threadOwners: [String(args.threadId)],
          bootedByPilot: ownersState?.[key]?.bootedByPilot ?? true,
        },
      };
      return null;
    }
    if (command === 'simulator_detach') return true;
    if (command === 'simulator_shutdown') {
      if (slowShutdown) await slowShutdown;
      if (shutdownError) throw shutdownError;
      devices = devices.map((device) =>
        device.udid === args.udid ? { ...device, state: 'Shutdown', uptimeSecs: null } : device,
      );
      return null;
    }
    if (command === 'simulator_rotate' && slowRotate) await slowRotate;
    if (command === 'simulator_input' && inputError) throw inputError;
    if (command === 'simulator_input' && slowInput) {
      const wait = slowInput;
      slowInput = undefined;
      await wait;
    }
    return null;
  }),
}));
const reported = vi.hoisted(() => [] as unknown[]);
vi.mock('../src/report', () => ({
  report: vi.fn(async (error: unknown) => {
    reported.push(error);
  }),
}));

const iphone = (udid: string, state: string, uptimeSecs?: number): SimDevice => ({
  udid,
  name: `iPhone ${udid}`,
  runtime: 'iOS 27.2',
  state,
  uptimeSecs: state === 'Booted' ? (uptimeSecs ?? 60) : null,
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  calls.length = 0;
  reported.length = 0;
  failList = false;
  slowInput = undefined;
  slowConnect = undefined;
  inputError = undefined;
  takesInput = true;
  opens = 0;
  slowOpen = undefined;
  openHandler = undefined;
  slowBoot = undefined;
  saved = '/Users/me/Desktop/Simulator-iPhone-20261201-101500.jpg';
  slowRotate = undefined;
  slowShutdown = undefined;
  shutdownError = undefined;
  daemonIsLocal = false;
  localDaemonError = undefined;
  consentState = undefined;
  consentError = undefined;
  consentStateHandler = undefined;
  setConsentHandler = undefined;
  ownersState = undefined;
  localStorage.clear();
  setVisibility('visible');
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const settle = () => act(async () => {});
/** The window shown, or minimized or hidden: what the webview reports for either. */
function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
}
const named = (command: string) => calls.filter((call) => call.command === command);

it('shows a booted device first and streams it while shown', async () => {
  devices = [iphone('A', 'Shutdown'), iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['B']);

  await act(async () => root.render(<SimulatorPane active={false} />));
  expect(named('simulator_close')).toHaveLength(1);
});

it('sends the pointer as touches in the device points, and keys as keys or text', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const screen = container.querySelector('canvas')!;
  screen.getBoundingClientRect = () => ({ left: 10, top: 20, width: 201, height: 437 }) as DOMRect;
  screen.setPointerCapture = () => {};
  const pointer = (type: string, x: number, y: number) =>
    screen.dispatchEvent(
      Object.assign(new MouseEvent(type, { bubbles: true, clientX: x, clientY: y }), {
        pointerId: 1,
      }),
    );
  await act(async () => {
    pointer('pointerdown', 10 + 100.5, 20 + 218.5);
    pointer('pointermove', 10 + 201, 20 + 437);
    pointer('pointerup', 10 + 201, 20 + 437);
  });
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'touch', phase: 'down', x: 201, y: 437 },
    { kind: 'touch', phase: 'move', x: 402, y: 874 },
    { kind: 'touch', phase: 'up', x: 402, y: 874 },
  ]);

  calls.length = 0;
  await act(async () => {
    screen.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    screen.dispatchEvent(new KeyboardEvent('keydown', { key: 'é', bubbles: true }));
    screen.dispatchEvent(new KeyboardEvent('keydown', { key: 'c', metaKey: true, bubbles: true }));
  });
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'key', key: 'return' },
    { kind: 'text', text: 'é' },
  ]);
});

it('sends each input only after the one before has landed', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const screen = container.querySelector('canvas')!;
  screen.getBoundingClientRect = () => ({ left: 0, top: 0, width: 402, height: 874 }) as DOMRect;
  screen.setPointerCapture = () => {};
  let land!: () => void;
  slowInput = new Promise((resolve) => (land = resolve));
  const pointer = (type: string) =>
    screen.dispatchEvent(
      Object.assign(new MouseEvent(type, { bubbles: true, clientX: 10, clientY: 10 }), {
        pointerId: 1,
      }),
    );
  await act(async () => {
    pointer('pointerdown');
    pointer('pointerup');
  });
  // The down is still on its way: the up waits behind it.
  expect(
    named('simulator_input').map((call) => (call.args.input as { phase: string }).phase),
  ).toEqual(['down']);
  await act(async () => land());
  await settle();
  expect(
    named('simulator_input').map((call) => (call.args.input as { phase: string }).phase),
  ).toEqual(['down', 'up']);
});

it('stops the stream while the window is hidden, and starts it again when it shows', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open')).toHaveLength(1);

  setVisibility('hidden');
  await act(async () => void document.dispatchEvent(new Event('visibilitychange')));
  expect(named('simulator_close')).toHaveLength(1);
  expect(named('simulator_open')).toHaveLength(1);

  setVisibility('visible');
  await act(async () => void document.dispatchEvent(new Event('visibilitychange')));
  await settle();
  expect(named('simulator_open')).toHaveLength(2);
});

it('sends nothing until the device takes input, and marks the screen once it does', async () => {
  devices = [iphone('B', 'Booted')];
  let connect!: () => void;
  slowConnect = new Promise((resolve) => (connect = resolve));
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const screen = container.querySelector('canvas')!;
  screen.getBoundingClientRect = () => ({ left: 0, top: 0, width: 402, height: 874 }) as DOMRect;
  screen.setPointerCapture = () => {};
  const home = container.querySelector<HTMLButtonElement>('button[aria-label="Home"]')!;
  const tap = () =>
    act(async () => {
      for (const type of ['pointerdown', 'pointerup'])
        screen.dispatchEvent(
          Object.assign(new MouseEvent(type, { bubbles: true, clientX: 10, clientY: 10 }), {
            pointerId: 1,
          }),
        );
    });
  // The screen streams while the device starts its input service; a touch now would wait
  // behind the connect and land late.
  expect(screen.hasAttribute('data-ready')).toBe(true);
  expect(screen.hasAttribute('data-input-ready')).toBe(false);
  expect(home.disabled).toBe(true);
  await tap();
  expect(named('simulator_input')).toHaveLength(0);

  await act(async () => connect());
  await settle();
  expect(screen.hasAttribute('data-input-ready')).toBe(true);
  expect(home.disabled).toBe(false);
  await tap();
  await settle();
  expect(named('simulator_input')).toHaveLength(2);
});

it('shows the screen without input where the device takes none', async () => {
  devices = [iphone('B', 'Booted')];
  takesInput = false;
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const screen = container.querySelector('canvas')!;
  screen.getBoundingClientRect = () => ({ left: 0, top: 0, width: 402, height: 874 }) as DOMRect;
  screen.setPointerCapture = () => {};
  expect(screen.hasAttribute('data-ready')).toBe(true);
  expect(screen.hasAttribute('data-view-only')).toBe(true);
  expect(container.querySelector('.simulator-note')?.textContent).toContain('Xcode 27');
  await act(async () => {
    for (const type of ['pointerdown', 'pointerup'])
      screen.dispatchEvent(
        Object.assign(new MouseEvent(type, { bubbles: true, clientX: 10, clientY: 10 }), {
          pointerId: 1,
        }),
      );
  });
  expect(named('simulator_input')).toHaveLength(0);
});

it('names the session each input was made for, and drops those queued for a closed one', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const screen = () => container.querySelector('canvas')!;
  const press = (type: string) => {
    const canvas = screen();
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 402, height: 874 }) as DOMRect;
    canvas.setPointerCapture = () => {};
    canvas.dispatchEvent(
      Object.assign(new MouseEvent(type, { bubbles: true, clientX: 10, clientY: 10 }), {
        pointerId: 1,
      }),
    );
  };
  let land!: () => void;
  slowInput = new Promise((resolve) => (land = resolve));
  await act(async () => {
    press('pointerdown');
    press('pointerup');
  });
  // The down is on its way; the up waits behind it when the pane closes and opens again.
  await act(async () => root.render(<SimulatorPane active={false} />));
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => land());
  await settle();
  const sent = named('simulator_input');
  expect(sent.map((call) => call.args.generation)).toEqual([1]);
  expect(sent.map((call) => (call.args.input as { phase: string }).phase)).toEqual(['down']);
  expect(named('simulator_connect_input').map((call) => call.args.generation)).toEqual([1, 2]);
});

it('does not report an input that its closed session canceled', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  let land!: () => void;
  slowInput = new Promise((resolve) => (land = resolve));
  const home = container.querySelector<HTMLButtonElement>('button[aria-label="Home"]')!;
  await act(async () => home.click());
  await act(async () => home.click());
  // The pane closes with one press on its way and one queued; the closed session fails both.
  await act(async () => root.render(<SimulatorPane active={false} />));
  inputError = new Error('the simulator action was canceled');
  await act(async () => land());
  await settle();
  expect(reported).toEqual([]);
});

it('starts a device that is off, then streams it', async () => {
  devices = [iphone('A', 'Shutdown')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open')).toHaveLength(0);
  const start = button('Start')!;
  expect(start.textContent).toBe('');
  expect(start.querySelector('svg')).not.toBeNull();
  expect(start.getAttribute('data-tooltip')).toBe('Start simulator');
  await act(async () => start.click());
  await settle();
  expect(named('simulator_boot').map((call) => call.args.udid)).toEqual(['A']);
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['A']);
});

it('streams a booted Android emulator and forwards touches, keys, Back, and Home', async () => {
  const id = 'android:Pixel_10';
  devices = [
    iphone('A', 'Shutdown'),
    { udid: id, name: 'Pixel 10', runtime: 'Android API 37', state: 'Booted', uptimeSecs: 5 },
  ];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual([id]);
  const back = container.querySelector<HTMLButtonElement>('button[aria-label="Back"]')!;
  const home = container.querySelector<HTMLButtonElement>('button[aria-label="Home"]')!;
  expect(back).not.toBeNull();
  expect(home).not.toBeNull();

  const screen = container.querySelector('canvas')!;
  screen.getBoundingClientRect = () =>
    ({
      left: 0,
      top: 0,
      width: 200,
      height: 400,
      right: 200,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON() {},
    }) as DOMRect;
  screen.setPointerCapture = () => {};

  await act(async () => {
    screen.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 100, clientY: 200 }),
    );
    screen.dispatchEvent(
      new MouseEvent('pointerup', { bubbles: true, clientX: 100, clientY: 200 }),
    );
    screen.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
    back.click();
    home.click();
  });
  await settle();
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'touch', phase: 'down', x: 201, y: 437 },
    { kind: 'touch', phase: 'up', x: 201, y: 437 },
    { kind: 'text', text: 'a' },
    { kind: 'button', button: 'back' },
    { kind: 'button', button: 'home' },
  ]);
});

it('offers Back only for an Android emulator', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(container.querySelector('button[aria-label="Home"]')).not.toBeNull();
  expect(container.querySelector('button[aria-label="Back"]')).toBeNull();
});

it('updates aspect ratio and touch coordinates when streamed frames rotate to landscape', async () => {
  const originalCreateImageBitmap = globalThis.createImageBitmap;
  const originalGetContext = HTMLCanvasElement.prototype.getContext;
  globalThis.createImageBitmap = vi.fn(
    async () => ({ width: 800, height: 400, close: vi.fn() }) as unknown as ImageBitmap,
  );
  HTMLCanvasElement.prototype.getContext = vi.fn(() => ({
    drawImage: vi.fn(),
  })) as unknown as typeof HTMLCanvasElement.prototype.getContext;
  try {
    devices = [
      {
        udid: 'android:Pixel_10',
        name: 'Pixel 10',
        runtime: 'Android API 37',
        state: 'Booted',
        uptimeSecs: 5,
      },
    ];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();

    // A landscape frame turns the screen from 402x874 pt to 874x402 pt.
    await act(async () => {
      lastChannel?.onmessage(new ArrayBuffer(8));
    });
    await settle();

    const screen = container.querySelector('canvas')!;
    expect(screen.style.aspectRatio).toBe('874 / 402');
    screen.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 400,
        height: 200,
        right: 400,
        bottom: 200,
        x: 0,
        y: 0,
        toJSON() {},
      }) as DOMRect;
    screen.setPointerCapture = () => {};
    await act(async () => {
      screen.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, clientX: 200, clientY: 100 }),
      );
      screen.dispatchEvent(
        new MouseEvent('pointerup', { bubbles: true, clientX: 200, clientY: 100 }),
      );
    });
    await settle();
    expect(named('simulator_input').map((call) => call.args.input)).toEqual([
      { kind: 'touch', phase: 'down', x: 437, y: 201 },
      { kind: 'touch', phase: 'up', x: 437, y: 201 },
    ]);
  } finally {
    globalThis.createImageBitmap = originalCreateImageBitmap;
    HTMLCanvasElement.prototype.getContext = originalGetContext;
  }
});

it('reports a failed listing and says there is nothing to show', async () => {
  failList = true;
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(reported).toHaveLength(1);
  expect(container.querySelector('.simulator-empty')?.textContent).toContain('No simulators');
});

it('follows the device booted last until the user picks one', async () => {
  vi.useFakeTimers();
  try {
    devices = [iphone('OLD', 'Booted', 86_400), iphone('A', 'Shutdown')];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();
    expect(container.querySelector('select')?.value).toBe('OLD');

    // An agent boots another device: the pane moves to it.
    devices = [iphone('OLD', 'Booted', 86_405), iphone('NEW', 'Booted', 5)];
    await act(async () => vi.advanceTimersByTime(5000));
    await settle();
    expect(container.querySelector('select')?.value).toBe('NEW');

    // The user picks the old one; a newer boot no longer moves the pane.
    const select = container.querySelector('select')!;
    await act(async () => {
      select.value = 'OLD';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    devices = [...devices, iphone('NEWER', 'Booted', 1)];
    await act(async () => vi.advanceTimersByTime(5000));
    await settle();
    expect(container.querySelector('select')?.value).toBe('OLD');
  } finally {
    vi.useRealTimers();
  }
});

it('rounds the screen like the device display, circular at any size', () => {
  const screen = { widthPx: 1206, heightPx: 2622, scale: 3, widthPt: 402, heightPt: 874 };
  expect(screenCorners({ ...screen, cornerRadiusPt: 62 })).toBe(
    `${(62 / 402) * 100}% / ${(62 / 874) * 100}%`,
  );
  expect(screenCorners(screen)).toBeUndefined();
});

it('picks the booted device started last, then an iPhone or Pixel, then any', () => {
  expect(firstDevice([iphone('OLD', 'Booted', 9000), iphone('NEW', 'Booted', 30)])?.udid).toBe(
    'NEW',
  );
  const ipad = { ...iphone('P', 'Shutdown'), name: 'iPad Air' };
  const pixel: SimDevice = {
    udid: 'android:Pixel_10',
    name: 'Pixel 10',
    runtime: 'Android API 37',
    state: 'Shutdown',
  };
  expect(firstDevice([ipad, pixel])?.udid).toBe('android:Pixel_10');
  expect(firstDevice([pixel, iphone('A', 'Shutdown')])?.udid).toBe('A');
  expect(firstDevice([ipad, iphone('A', 'Shutdown')])?.udid).toBe('A');
  expect(firstDevice([iphone('A', 'Shutdown'), { ...ipad, state: 'Booted' }])?.udid).toBe('P');
  expect(firstDevice([ipad])?.udid).toBe('P');
  expect(firstDevice([])).toBeUndefined();
});

it('keeps a pointer outside the screen on its edge', () => {
  const rect = { left: 0, top: 0, width: 100, height: 200 };
  const screen = { widthPt: 400, heightPt: 800 };
  expect(toPoints(rect, screen, -5, 250)).toEqual({ x: 0, y: 800 });
  expect(toPoints(rect, screen, 50, 100)).toEqual({ x: 200, y: 400 });
});

/** An Android foldable, booted: it folds, and rotates too. */
const androidFold: SimDevice = {
  udid: 'android:Pixel_Fold',
  name: 'Pixel Fold',
  runtime: 'Android API 35',
  state: 'Booted',
  uptimeSecs: 60,
  foldable: { minAngle: 0, maxAngle: 180 },
};

/** An iPhone Duo, booted: a foldable. */
const duo = (udid: string): SimDevice => ({
  ...iphone(udid, 'Booted'),
  name: 'iPhone Duo',
  foldable: { minAngle: 0, maxAngle: 180 },
});

const button = (label: string) =>
  container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);

/** A key pressed on the device's screen, and whether the screen took it from the window. */
function press(key: string, modifiers: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', {
    key,
    bubbles: true,
    cancelable: true,
    ...modifiers,
  });
  let reachedWindow = false;
  const heard = () => (reachedWindow = true);
  window.addEventListener('keydown', heard);
  container.querySelector('canvas')!.dispatchEvent(event);
  window.removeEventListener('keydown', heard);
  return { taken: event.defaultPrevented && !reachedWindow };
}

it('locks, rotates and saves a screenshot from its buttons, and says where it went', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => {
    button('Lock')!.click();
    button('Rotate')!.click();
    button('Save screenshot')!.click();
  });
  await settle();
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'button', button: 'lock' },
  ]);
  expect(named('simulator_rotate').map((call) => call.args)).toEqual([
    { generation: 1, direction: 'right' },
  ]);
  expect(named('simulator_save_screenshot').map((call) => call.args)).toEqual([
    { generation: 1, deviceName: 'iPhone B' },
  ]);
  expect(container.querySelector('.simulator-note[role="status"]')?.textContent).toBe(
    'Saved to Desktop',
  );
  // A device that is not foldable shows no poses.
  expect(button('Closed')).toBeNull();

  // A save that fails is reported (to the window's debug log), and says nothing here.
  saved = new Error('no Desktop or home folder to save the screenshot in');
  await act(async () => button('Save screenshot')!.click());
  await settle();
  expect(reported).toEqual([saved]);
});

it('takes the device shortcuts on its focused screen, and leaves the rest to the window', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const taken: Record<string, boolean> = {};
  await act(async () => {
    taken.home = press('H', { metaKey: true, shiftKey: true }).taken;
    taken.lock = press('l', { metaKey: true }).taken;
    taken.up = press('ArrowUp', { metaKey: true }).taken;
    taken.down = press('ArrowDown', { ctrlKey: true }).taken;
    taken.right = press('ArrowRight', { metaKey: true }).taken;
    taken.left = press('ArrowLeft', { metaKey: true }).taken;
    // A held key's repeats are the device's, and turn it no further.
    taken.held = press('ArrowRight', { metaKey: true, repeat: true }).taken;
    // ⌘S is the menu bar's Save, not the device's.
    taken.save = press('s', { metaKey: true }).taken;
    // Bound to the window's own commands, or none of the device's.
    taken.shiftUp = press('ArrowUp', { metaKey: true, shiftKey: true }).taken;
    taken.altLeft = press('ArrowLeft', { metaKey: true, altKey: true }).taken;
    taken.other = press('k', { metaKey: true }).taken;
  });
  await settle();
  expect(taken).toEqual({
    home: true,
    lock: true,
    up: true,
    down: true,
    right: true,
    left: true,
    held: true,
    save: false,
    shiftUp: false,
    altLeft: false,
    other: false,
  });
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'button', button: 'home' },
    { kind: 'button', button: 'lock' },
    { kind: 'button', button: 'volumeUp' },
    { kind: 'button', button: 'volumeDown' },
  ]);
  expect(named('simulator_rotate').map((call) => call.args.direction)).toEqual(['right', 'left']);
  // The menu bar's Save, sent to the focused screen, saves no screenshot: only the button does.
  await act(async () => {
    container.querySelector('canvas')!.focus();
    send('save');
  });
  await settle();
  expect(named('simulator_save_screenshot')).toHaveLength(0);
});

it('never holds a touch, key, button or fold behind a rotation, and turns one turn at a time', async () => {
  let rotated!: () => void;
  slowRotate = new Promise((resolve) => (rotated = resolve));
  devices = [androidFold];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => button('Fold')!.click());
  await act(async () => {
    button('Rotate')!.click();
    button('Rotate')!.click();
    button('Lock')!.click();
    press('ArrowUp', { metaKey: true });
    button('Half open')!.click();
  });
  await settle();
  // The first rotation has not answered: the second waits for it, and nothing else does.
  expect(named('simulator_rotate')).toHaveLength(1);
  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'button', button: 'lock' },
    { kind: 'button', button: 'volumeUp' },
  ]);
  expect(named('simulator_fold').map((call) => call.args.pose)).toEqual(['half_open']);
  await act(async () => rotated());
  await settle();
  expect(named('simulator_rotate')).toHaveLength(2);
});

it('offers no rotation on iPhone Duo, which turns with its fold, and rotates an Android foldable', async () => {
  devices = [duo('DUO'), androidFold];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('DUO');
  expect(button('Rotate')).toBeNull();
  expect(button('Fold')).not.toBeNull();
  let taken = { right: true, left: true };
  await act(async () => {
    taken = {
      right: press('ArrowRight', { metaKey: true }).taken,
      left: press('ArrowLeft', { metaKey: true }).taken,
    };
  });
  await settle();
  expect(taken).toEqual({ right: false, left: false });
  expect(named('simulator_rotate')).toHaveLength(0);

  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'android:Pixel_Fold';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  await act(async () => {
    button('Rotate')!.click();
    press('ArrowLeft', { metaKey: true });
  });
  await settle();
  expect(named('simulator_rotate').map((call) => call.args.direction)).toEqual(['right', 'left']);
});

it('drops the rotations of a session that ended, so the next session turns at once', async () => {
  // devicectl never answers the first session's rotation.
  slowRotate = new Promise(() => {});
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => {
    button('Rotate')!.click();
    button('Rotate')!.click();
  });
  await settle();
  expect(named('simulator_rotate').map((call) => call.args.generation)).toEqual([1]);
  await act(async () => root.render(<SimulatorPane active={false} />));
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => button('Rotate')!.click());
  await settle();
  expect(named('simulator_rotate').map((call) => call.args.generation)).toEqual([1, 2]);
});

it('leaves the device shortcuts to the window until the device takes input', async () => {
  let connected!: () => void;
  slowConnect = new Promise((resolve) => (connected = resolve));
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  let taken = true;
  await act(async () => {
    taken = press('l', { metaKey: true }).taken;
  });
  expect(taken).toBe(false);
  expect(named('simulator_input')).toHaveLength(0);
  await act(async () => connected());
  await settle();
  await act(async () => {
    taken = press('l', { metaKey: true }).taken;
  });
  await settle();
  expect(taken).toBe(true);
  expect(named('simulator_input')).toHaveLength(1);
});

it('folds a foldable to each pose and by the hinge slider, drawing the display the fold shows', async () => {
  devices = [duo('DUO')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const canvas = () => container.querySelector('canvas')!;
  // iPhone Duo starts folded (cover display, portrait, 0°) until a fold says otherwise.
  expect(button('Fold')!.getAttribute('data-tooltip')).toBe('Fold · Closed (0°)');
  expect(container.querySelector('.simulator-fold-popover')).toBeNull();

  await act(async () => button('Fold')!.click());
  expect(button('Fold')!.getAttribute('aria-expanded')).toBe('true');
  expect(button('Closed')!.getAttribute('aria-pressed')).toBe('true');

  await act(async () => button('Half open')!.click());
  await settle();
  expect(canvas().style.aspectRatio).toBe('951 / 669');
  expect(button('Half open')!.getAttribute('aria-pressed')).toBe('true');

  await act(async () => button('Open')!.click());
  await settle();
  expect(button('Open')!.getAttribute('aria-pressed')).toBe('true');

  await act(async () => button('Closed')!.click());
  await settle();
  expect(canvas().style.aspectRatio).toBe('466 / 678');
  expect(button('Closed')!.getAttribute('aria-pressed')).toBe('true');
  expect(button('Open')!.getAttribute('aria-pressed')).toBe('false');
  expect(named('simulator_fold').map((call) => [call.args.pose, call.args.angle])).toEqual([
    ['half_open', null],
    ['open', null],
    ['closed', null],
  ]);

  // The hinge slider spans the full 0° to 180° range inside the popover.
  // Angles <= 36° stay on the cover display (Closed), 37°–174° show the inner display with
  // a fold crease (Half), and >= 175° show the flat inner display (Open).
  const slider = container.querySelector<HTMLInputElement>('input[aria-label="Hinge angle"]')!;
  expect([slider.min, slider.max, slider.value]).toEqual(['0', '180', '0']);
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    setValue.call(slider, '20');
    slider.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await settle();
  expect(named('simulator_fold').at(-1)?.args).toEqual({ generation: 1, pose: null, angle: 20 });
  expect(canvas().style.aspectRatio).toBe('466 / 678');
  expect(button('Closed')!.getAttribute('aria-pressed')).toBe('true');
  expect(container.querySelector('.simulator-fold-crease')).toBeNull();
  expect(container.querySelector('.simulator-hinge-value')?.textContent).toBe('20°');

  await act(async () => {
    setValue.call(slider, '63');
    slider.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await settle();
  expect(named('simulator_fold').at(-1)?.args).toEqual({ generation: 1, pose: null, angle: 63 });
  expect(canvas().style.aspectRatio).toBe('951 / 669');
  expect(button('Half open')!.getAttribute('aria-pressed')).toBe('true');
  expect(container.querySelector('.simulator-fold-crease')).not.toBeNull();
  expect(container.querySelector('.simulator-hinge-value')?.textContent).toBe('63°');

  // Escape closes the fold popover.
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  });
  expect(container.querySelector('.simulator-fold-popover')).toBeNull();
});

it('always streams at 30 fps and full resolution without frame rate or resolution selectors', async () => {
  daemonIsLocal = true;
  consentState = { agentToolsEnabled: true, deviceAllowed: true };
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open').at(-1)?.args).toMatchObject({ maxWidth: null, fps: 30 });
  await act(async () => button('Display')!.click());
  expect(button('Display')!.getAttribute('aria-expanded')).toBe('true');
  expect(container.querySelector('select[aria-label="Frame rate"]')).toBeNull();
  expect(container.querySelector('select[aria-label="Resolution"]')).toBeNull();
});

it('names a hinge angle by the pose it is nearest', () => {
  expect([0, 36, 37, 110, 174, 175, 180].map(poseOf)).toEqual([
    'closed',
    'closed',
    'half_open',
    'half_open',
    'half_open',
    'open',
    'open',
  ]);
});

/** A pointer pressed at (`x`, `y`) on a screen drawn 951 by 669 at the origin. */
async function touchInner(x: number, y: number) {
  const canvas = container.querySelector('canvas')!;
  canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 951, height: 669 }) as DOMRect;
  canvas.setPointerCapture = () => {};
  await act(async () => {
    canvas.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: x, clientY: y }));
  });
  await settle();
  return named('simulator_input').at(-1)?.args.input;
}

it('draws and touches the screen the host says changed, as when an agent folds the device', async () => {
  devices = [duo('DUO')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await screenChanged(opens, INNER);
  expect(container.querySelector('canvas')!.style.aspectRatio).toBe('951 / 669');
  expect(await touchInner(500, 300)).toEqual({
    kind: 'touch',
    phase: 'down',
    x: expect.closeTo(500, 6),
    y: expect.closeTo(300, 6),
  });
  // A change for a session this pane no longer shows changes nothing.
  await screenChanged(opens - 1, COVER);
  expect(container.querySelector('canvas')!.style.aspectRatio).toBe('951 / 669');
});

it('keeps a screen change the host told before the session it is for opened', async () => {
  let opened!: () => void;
  slowOpen = new Promise((resolve) => (opened = resolve));
  devices = [duo('DUO')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await screenChanged(opens, INNER);
  await act(async () => opened());
  await settle();
  expect(container.querySelector('canvas')!.style.aspectRatio).toBe('951 / 669');
  expect(await touchInner(475, 334)).toEqual({
    kind: 'touch',
    phase: 'down',
    x: expect.closeTo(475, 6),
    y: expect.closeTo(334, 6),
  });
});

/** The pane's button whose visible text or aria-label is `text`. */
const labeled = (text: string) =>
  Array.from(container.querySelectorAll('button')).find(
    (entry) => entry.textContent === text || entry.getAttribute('aria-label') === text,
  );

it('detaches automatically when the panel closes and reattaches when it reopens', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['B']);
  expect(labeled('Detach')).toBeUndefined();
  expect(named('simulator_detach')).toHaveLength(0);

  // Closing the panel stops streaming and detaches the device while leaving it on.
  await act(async () => root.render(<SimulatorPane active={false} />));
  await settle();
  expect(named('simulator_detach').map((call) => call.args)).toEqual([{ udid: 'B' }]);
  expect(named('simulator_shutdown')).toHaveLength(0);

  // Reopening the panel reattaches automatically via simulator_open.
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['B', 'B']);
  expect(container.querySelector('canvas')).not.toBeNull();
  expect(named('simulator_detach')).toHaveLength(1);
});

it('detaches automatically when the simulator tab unmounts', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_detach')).toHaveLength(0);

  await act(async () => root.unmount());
  expect(named('simulator_detach').map((call) => call.args)).toEqual([{ udid: 'B' }]);
  root = createRoot(container);
});

it('shows a centered loading spinner while starting a device and while waiting for the first frame', async () => {
  devices = [iphone('A', 'Shutdown')];
  let booted!: () => void;
  let opened!: () => void;
  slowBoot = new Promise((resolve) => (booted = resolve));
  slowOpen = new Promise((resolve) => (opened = resolve));
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  await act(async () => button('Start')!.click());
  expect(labeled('Starting')?.disabled).toBe(true);
  expect(container.querySelector('.simulator-loading[role="status"]')?.textContent).toBe(
    'Starting iPhone A…',
  );
  expect(container.querySelector('.simulator-loading .simulator-spinner')).not.toBeNull();

  // Boot settles; while simulator_open is still connecting, a centered spinner overlays the stage.
  await act(async () => booted());
  await settle();
  expect(container.querySelector('.simulator-screen-loading .simulator-spinner')).not.toBeNull();

  await act(async () => opened());
  await settle();
  expect(container.querySelector('.simulator-screen-loading')).toBeNull();
  expect(container.querySelector('canvas')).not.toBeNull();
});

it('turns a device off, saying so while it stops', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  let stopped!: () => void;
  slowShutdown = new Promise((resolve) => (stopped = resolve));
  await act(async () => labeled('Off')!.click());
  expect(named('simulator_shutdown').map((call) => call.args)).toEqual([{ udid: 'B' }]);
  expect(labeled('Stopping')?.disabled).toBe(true);
  await act(async () => stopped());
  await settle();
  expect(container.querySelector('canvas')).toBeNull();
  expect(labeled('Start')).toBeDefined();
  expect(reported).toEqual([]);
});

it('shows the device again where turning it off failed', async () => {
  devices = [iphone('B', 'Booted')];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  shutdownError = new Error('simctl shutdown failed');
  await act(async () => labeled('Off')!.click());
  await settle();
  expect(reported).toEqual([shutdownError]);
  // The host ended the session before the shutdown failed: the pane opens it again.
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['B', 'B']);
  expect(labeled('Off')?.disabled).toBe(false);
});

it('follows an active local agent device until the user picks one or detaches, and shows the agent badge', async () => {
  devices = [iphone('B', 'Booted', 60), iphone('C', 'Booted', 120)];
  daemonIsLocal = true;
  const status = () => container.querySelector('.simulator-agent')?.textContent;
  await act(async () => root.render(<SimulatorPane active agentDevices="" />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');
  expect(status()).toBeUndefined();

  // Agent starts acting on B: badge shows and relists immediately.
  const listsBefore = named('simulator_devices').length;
  await act(async () => root.render(<SimulatorPane active agentDevices={'A\nB'} />));
  await settle();
  expect(status()).toBe('Agent is using this device');
  expect(named('simulator_devices').length).toBeGreaterThan(listsBefore);

  // Before the user picks a device, an agent acting on C moves the pane to C and shows the badge.
  await act(async () => root.render(<SimulatorPane active agentDevices="C" />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('C');
  expect(named('simulator_open').at(-1)?.args.udid).toBe('C');
  expect(status()).toBe('Agent is using this device');

  // Once the user picks B, another device's agent no longer moves the pane or shows the badge.
  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'B';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');
  expect(status()).toBeUndefined();

  // Nor does one while the panel is closed.
  await act(async () => root.render(<SimulatorPane active agentDevices="B" />));
  await settle();
  expect(status()).toBe('Agent is using this device');
  await act(async () => root.render(<SimulatorPane active={false} agentDevices="B" />));
  expect(named('simulator_detach').map((call) => call.args)).toEqual([{ udid: 'B' }]);
});

it('says nothing of agents and does not follow them where the daemon is remote or lacks consent', async () => {
  devices = [iphone('B', 'Booted', 60), iphone('C', 'Booted', 120)];
  daemonIsLocal = false;
  await act(async () => root.render(<SimulatorPane active agentDevices="C" />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');
  expect(container.querySelector('canvas')).not.toBeNull();
  expect(container.querySelector('.simulator-agent')).toBeNull();
  expect(container.querySelector('.simulator-consent-bar')).toBeNull();
  // Settings menu button is hidden when daemon returns null consent.
  expect(button('Display')).toBeNull();
});

it('lets the user grant/revoke per-device consent and toggle global agent tools', async () => {
  daemonIsLocal = true;
  consentState = { agentToolsEnabled: true, deviceAllowed: false };
  devices = [iphone('IOS-CONSENT-1', 'Booted', 10)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  expect(container.querySelector('.simulator-consent-bar')?.textContent).toContain(
    'Agent access to iPhone IOS-CONSENT-1 is off.',
  );
  const allowBtn = labeled('Let agent use it');
  expect(allowBtn).toBeDefined();
  await act(async () => allowBtn!.click());
  await settle();
  expect(named('simulator_set_consent')).toEqual([
    { command: 'simulator_set_consent', args: { udid: 'IOS-CONSENT-1', allowed: true } },
  ]);
  expect(container.querySelector('.simulator-consent-bar')).toBeNull();

  // Display menu exposes per-device revocation and global toggle.
  await act(async () => button('Display')!.click());
  const deviceBox = container.querySelector<HTMLInputElement>(
    'input[aria-label="Allow agent on this device"]',
  )!;
  const globalBox = container.querySelector<HTMLInputElement>(
    'input[aria-label="Allow agents to use simulators"]',
  )!;
  expect(deviceBox.checked).toBe(true);
  expect(globalBox.checked).toBe(true);

  await act(async () => deviceBox.click());
  await settle();
  expect(named('simulator_set_consent').at(-1)?.args).toEqual({
    udid: 'IOS-CONSENT-1',
    allowed: false,
  });

  // Turning off global agent simulator tools disables the per-device checkbox and shows Enable bar.
  await act(async () => globalBox.click());
  await settle();
  expect(named('simulator_set_agent_enabled').at(-1)?.args).toEqual({ enabled: false });
  expect(
    container.querySelector<HTMLInputElement>('input[aria-label="Allow agent on this device"]')
      ?.disabled,
  ).toBe(true);
  expect(container.querySelector('.simulator-consent-bar')?.textContent).toContain(
    'Agent simulator tools are disabled.',
  );

  await act(async () => labeled('Enable')!.click());
  await settle();
  expect(named('simulator_set_agent_enabled').at(-1)?.args).toEqual({ enabled: true });
});

it('clears stale consent UI when reconnecting to an older daemon without simulator_consent and reports toggle errors', async () => {
  vi.useFakeTimers();
  try {
    daemonIsLocal = true;
    consentState = { agentToolsEnabled: false, deviceAllowed: false };
    devices = [iphone('IOS-RECONNECT-1', 'Booted', 10)];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();
    expect(container.querySelector('.simulator-consent-bar')?.textContent).toContain(
      'Agent simulator tools are disabled.',
    );

    // If enabling fails (e.g. daemon downgraded before relist), error goes to report() and state stays off.
    consentError = new Error(
      'Connected daemon does not support simulator consent; update or restart the daemon first.',
    );
    await act(async () => labeled('Enable')!.click());
    await settle();
    expect(reported).toEqual([consentError]);
    expect(container.querySelector('.simulator-consent-bar')?.textContent).toContain(
      'Agent simulator tools are disabled.',
    );

    // On relist against an older daemon (`simulator_consent_state` returns null and
    // `simulator_is_local_daemon` returns false), stale consent UI clears.
    consentError = undefined;
    consentState = undefined;
    daemonIsLocal = false;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await settle();
    expect(container.querySelector('.simulator-consent-bar')).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it('keeps the latest consent state when rapid ON/OFF toggles resolve out of order', async () => {
  daemonIsLocal = true;
  consentState = { agentToolsEnabled: true, deviceAllowed: false };
  devices = [iphone('IOS-RACE-1', 'Booted', 10)];

  let resolveFirst!: (state: { agentToolsEnabled: boolean; deviceAllowed: boolean }) => void;
  let resolveSecond!: (state: { agentToolsEnabled: boolean; deviceAllowed: boolean }) => void;
  let toggleCall = 0;
  setConsentHandler = () => {
    toggleCall += 1;
    if (toggleCall === 1) {
      return new Promise((resolve) => {
        resolveFirst = resolve;
      });
    }
    return new Promise((resolve) => {
      resolveSecond = resolve;
    });
  };

  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  await act(async () => button('Display')!.click());
  const deviceBox = () =>
    container.querySelector<HTMLInputElement>('input[aria-label="Allow agent on this device"]')!;
  expect(deviceBox().checked).toBe(false);

  // Rapid ON then OFF: second (OFF) resolves BEFORE first (ON).
  await act(async () => deviceBox().click());
  await act(async () => deviceBox().click());
  expect(toggleCall).toBe(2);

  await act(async () => resolveSecond({ agentToolsEnabled: true, deviceAllowed: false }));
  await settle();
  expect(deviceBox().checked).toBe(false);

  // Stale first (ON) response resolves later and must be ignored.
  await act(async () => resolveFirst({ agentToolsEnabled: true, deviceAllowed: true }));
  await settle();
  expect(deviceBox().checked).toBe(false);
  expect(labeled('Let agent use it')).not.toBeNull();
});

it('preserves the newly selected device consent when switching devices mid-toggle', async () => {
  daemonIsLocal = true;
  devices = [iphone('IOS-SWITCH-A', 'Booted', 10), iphone('IOS-SWITCH-B', 'Booted', 20)];

  let resolveToggleA!: (state: { agentToolsEnabled: boolean; deviceAllowed: boolean }) => void;
  let resolveRefreshB!: (
    state: { agentToolsEnabled: boolean; deviceAllowed: boolean } | null,
  ) => void;
  setConsentHandler = () =>
    new Promise((resolve) => {
      resolveToggleA = resolve;
    });
  consentStateHandler = (udid) => {
    if (udid === 'IOS-SWITCH-B') {
      return new Promise((resolve) => {
        resolveRefreshB = resolve;
      });
    }
    return Promise.resolve({ agentToolsEnabled: true, deviceAllowed: false });
  };

  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const deviceSelect = () => container.querySelector<HTMLSelectElement>('select')!;
  expect(deviceSelect().value).toBe('IOS-SWITCH-A');

  // Start toggling consent ON for device A (stays in flight).
  await act(async () => labeled('Let agent use it')!.click());

  // Switch to device B while A's toggle is still in flight; B's refreshConsent is also in flight.
  await act(async () => {
    const el = deviceSelect();
    el.value = 'IOS-SWITCH-B';
    el.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(deviceSelect().value).toBe('IOS-SWITCH-B');

  // Device A's toggle resolves BEFORE device B's refreshConsent finishes: it must NOT bump
  // consentSeq past B's refresh or discard B's consent response.
  await act(async () => resolveToggleA({ agentToolsEnabled: true, deviceAllowed: true }));
  await settle();
  await act(async () => resolveRefreshB({ agentToolsEnabled: true, deviceAllowed: false }));
  await settle();
  expect(container.querySelector('.simulator-consent-bar')?.textContent).toContain(
    'Agent access to iPhone IOS-SWITCH-B is off.',
  );
});

it('clears consent UI immediately when simulator_is_local_daemon flips from true to false', async () => {
  vi.useFakeTimers();
  try {
    daemonIsLocal = true;
    consentState = { agentToolsEnabled: true, deviceAllowed: false };
    devices = [iphone('IOS-FLIP-1', 'Booted', 10)];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();
    expect(labeled('Let agent use it')).not.toBeNull();

    // Even if `simulator_consent_state` has not resolved yet on the next tick,
    // `checkLocal` flipping to `false` clears `consentEntry` immediately.
    daemonIsLocal = false;
    consentStateHandler = () => new Promise(() => {});
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await settle();
    expect(container.querySelector('.simulator-consent-bar')).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it('fails closed when simulator_is_local_daemon rejects', async () => {
  localDaemonError = new Error('daemon link closed');
  consentState = undefined;
  devices = [iphone('IOS-FAIL-A', 'Booted', 10), iphone('IOS-FAIL-B', 'Booted', 20)];
  await act(async () => root.render(<SimulatorPane active agentDevices="IOS-FAIL-B" />));
  await settle();
  // Must stay on first device (no agent device following) and hide the agent badge & consent UI.
  expect(container.querySelector<HTMLSelectElement>('select')?.value).toBe('IOS-FAIL-A');
  expect(container.querySelector('.simulator-agent')).toBeNull();
  expect(container.querySelector('.simulator-consent-bar')).toBeNull();
});

it('keeps session controls at the top and device buttons in a bottom bar below the screen', async () => {
  daemonIsLocal = true;
  consentState = { agentToolsEnabled: true, deviceAllowed: true };
  devices = [androidFold, iphone('B', 'Booted', 120)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  const pane = container.querySelector('.simulator')!;
  const children = Array.from(pane.children).map((el) => el.className);
  expect(children).toEqual(['simulator-controls', 'simulator-stage', 'simulator-device-controls']);

  const top = container.querySelector('.simulator-controls')!;
  const bottom = container.querySelector('.simulator-device-controls')!;
  const topButtons = Array.from(top.querySelectorAll('button'));
  expect(topButtons.map((b) => b.getAttribute('aria-label'))).toEqual([
    'Side by side',
    'All running simulators',
    'Display',
    'Off',
  ]);
  expect(topButtons.every((b) => b.textContent === '' && b.querySelector('svg') !== null)).toBe(
    true,
  );
  expect(topButtons.map((b) => b.getAttribute('data-tooltip'))).toEqual([
    'Side by side',
    'All running simulators (2)',
    'Simulator settings',
    'Shut down device',
  ]);
  expect(topButtons.every((b) => !b.hasAttribute('title'))).toBe(true);
  expect(
    Array.from(bottom.querySelectorAll('button')).map((b) => b.getAttribute('aria-label')),
  ).toEqual(['Back', 'Home', 'Lock', 'Rotate', 'Fold', 'Save screenshot']);
  const bottomIconButtons = Array.from(bottom.querySelectorAll('button')).filter(
    (b) => b.querySelector('svg') !== null,
  );
  expect(bottomIconButtons.map((b) => b.getAttribute('data-tooltip'))).toEqual([
    'Back',
    'Home (⌘⇧H)',
    'Lock (⌘L)',
    'Rotate clockwise (⌘→)',
    'Fold · Open (180°)',
    'Save screenshot to Desktop',
  ]);
  expect(bottomIconButtons.every((b) => !b.hasAttribute('title'))).toBe(true);

  // iOS also uses the bottom bar for device controls (without Back).
  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'B';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(
    Array.from(container.querySelectorAll('.simulator-device-controls button')).map((b) =>
      b.getAttribute('aria-label'),
    ),
  ).toEqual(['Home', 'Lock', 'Rotate', 'Save screenshot']);
});

it('shows Stopping on the stage and stays on the stopped device when another is still booted', async () => {
  daemonIsLocal = true;
  consentState = { agentToolsEnabled: true, deviceAllowed: true };
  devices = [iphone('A', 'Booted', 10), iphone('B', 'Booted', 120)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('A');

  let stopped!: () => void;
  slowShutdown = new Promise((resolve) => (stopped = resolve));
  await act(async () => labeled('Off')!.click());

  expect(named('simulator_shutdown').map((call) => call.args)).toEqual([{ udid: 'A' }]);
  expect(labeled('Stopping')?.disabled).toBe(true);
  expect(labeled('Display')?.disabled).toBe(true);
  expect(container.querySelector('canvas')).toBeNull();
  expect(container.querySelector('.simulator-device-controls')).toBeNull();
  expect(container.querySelector('.simulator-empty[role="status"]')?.textContent).toBe(
    'Stopping iPhone A…',
  );
  expect(container.querySelector('.simulator-loading .simulator-spinner')).not.toBeNull();

  await act(async () => stopped());
  await settle();

  // Stays on iPhone A (now off) instead of jumping to booted iPhone B, and does not reopen A.
  expect(container.querySelector('select')?.value).toBe('A');
  expect(labeled('Start')).toBeDefined();
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['A']);
  expect(reported).toEqual([]);
});

it('lets the user switch to another booted device while the first is stopping', async () => {
  devices = [iphone('A', 'Booted', 10), iphone('B', 'Booted', 120)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  let stopped!: () => void;
  slowShutdown = new Promise((resolve) => (stopped = resolve));
  await act(async () => labeled('Off')!.click());
  expect(labeled('Stopping')?.disabled).toBe(true);

  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'B';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();

  expect(container.querySelector('canvas')).not.toBeNull();
  expect(labeled('Off')?.disabled).toBe(false);
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['A', 'B']);

  await act(async () => stopped());
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');
});

it('stays on an agent-followed device after turning it off', async () => {
  daemonIsLocal = true;
  devices = [iphone('A', 'Booted', 10), iphone('B', 'Booted', 120)];
  await act(async () => root.render(<SimulatorPane active agentDevices="B" />));
  await settle();
  expect(container.querySelector('select')?.value).toBe('B');

  await act(async () => labeled('Off')!.click());
  await settle();

  expect(named('simulator_shutdown').map((call) => call.args)).toEqual([{ udid: 'B' }]);
  expect(container.querySelector('select')?.value).toBe('B');
  expect(labeled('Start')).toBeDefined();
});

it('keeps showing Stopping across transitional Shutting Down polls until shutdown settles', async () => {
  vi.useFakeTimers();
  try {
    devices = [iphone('A', 'Booted', 10)];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();

    let stopped!: () => void;
    slowShutdown = new Promise((resolve) => (stopped = resolve));
    await act(async () => labeled('Off')!.click());

    // A periodic poll reports CoreSimulator's transitional state before shutdown finishes.
    devices = [iphone('A', 'Shutting Down', 10)];
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await settle();

    expect(labeled('Stopping')?.disabled).toBe(true);
    expect(labeled('Start')).toBeUndefined();
    expect(container.querySelector('.simulator-empty[role="status"]')?.textContent).toBe(
      'Stopping iPhone A…',
    );

    await act(async () => stopped());
    await settle();
    expect(labeled('Start')).toBeDefined();
    expect(container.querySelector('.simulator-empty[role="status"]')).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it('does not reopen another selected device when a background shutdown fails', async () => {
  devices = [iphone('A', 'Booted', 10), iphone('B', 'Booted', 120)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  let failShutdown!: () => void;
  slowShutdown = new Promise((resolve) => (failShutdown = resolve));
  shutdownError = new Error('simctl shutdown failed');
  await act(async () => labeled('Off')!.click());

  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'B';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['A', 'B']);

  await act(async () => failShutdown());
  await settle();

  expect(reported).toEqual([shutdownError]);
  expect(named('simulator_open').map((call) => call.args.udid)).toEqual(['A', 'B']);
  expect(container.querySelector('select')?.value).toBe('B');
});

it('orders booted devices above off devices in the device list while keeping relative order', async () => {
  const input: SimDevice[] = [
    iphone('OFF-1', 'Shutdown'),
    { udid: 'android:Pixel_10', name: 'Pixel 10', runtime: 'Android API 37', state: 'Booted' },
    iphone('OFF-2', 'Shutdown'),
    { udid: 'android:Pixel_9', name: 'Pixel 9', runtime: 'Android API 36', state: 'Booted' },
    iphone('OFF-3', 'Shutting Down'),
  ];
  expect(orderDevices(input).map((entry) => entry.udid)).toEqual([
    'android:Pixel_10',
    'android:Pixel_9',
    'OFF-1',
    'OFF-2',
    'OFF-3',
  ]);

  devices = input;
  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  const options = Array.from(container.querySelectorAll('select[aria-label="Device"] option')).map(
    (option) => option.textContent,
  );
  expect(options).toEqual([
    'Pixel 10 · Android API 37',
    'Pixel 9 · Android API 36',
    'iPhone OFF-1 · iOS 27.2 (off)',
    'iPhone OFF-2 · iOS 27.2 (off)',
    'iPhone OFF-3 · iOS 27.2 (off)',
  ]);
});

it('shows InstantTooltip explanations on hover for simulator icon buttons and hides Display tooltip while its menu is open', async () => {
  Object.assign(HTMLElement.prototype, {
    showPopover(this: HTMLElement) {
      this.setAttribute('data-open', '');
    },
    hidePopover(this: HTMLElement) {
      this.removeAttribute('data-open');
    },
  });
  try {
    daemonIsLocal = true;
    consentState = { agentToolsEnabled: true, deviceAllowed: true };
    devices = [
      { udid: 'android:Pixel_10', name: 'Pixel 10', runtime: 'Android API 37', state: 'Booted' },
    ];
    await act(async () =>
      root.render(
        <>
          <SimulatorPane active />
          <InstantTooltip />
        </>,
      ),
    );
    await settle();

    const tooltip = document.getElementById('instant-tooltip')!;
    const hover = (target: Element) =>
      target.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));

    hover(button('Display')!);
    expect(tooltip.hasAttribute('data-open')).toBe(true);
    expect(tooltip.textContent).toBe('Simulator settings');

    hover(button('Off')!);
    expect(tooltip.textContent).toBe('Shut down device');

    hover(button('Home')!);
    expect(tooltip.textContent).toBe('Home (⌘⇧H)');

    hover(button('Save screenshot')!);
    expect(tooltip.textContent).toBe('Save screenshot to Desktop');

    // Opening the Display menu removes the Display button's tooltip so it does not cover the menu.
    hover(button('Display')!);
    expect(tooltip.textContent).toBe('Simulator settings');
    await act(async () => button('Display')!.click());
    expect(button('Display')!.hasAttribute('data-tooltip')).toBe(false);
  } finally {
    Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
    Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
  }
});

it('coalesces queued pointermove events to the latest drag position without overtaking pointerup', async () => {
  devices = [iphone('A', 'Booted', 10)];
  await act(async () => root.render(<SimulatorPane active />));
  await settle();

  const canvas = container.querySelector('canvas')!;
  canvas.getBoundingClientRect = () =>
    ({
      left: 0,
      top: 0,
      width: 200,
      height: 400,
      right: 200,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON() {},
    }) as DOMRect;
  canvas.setPointerCapture = () => {};

  let releaseDown!: () => void;
  slowInput = new Promise((resolve) => (releaseDown = resolve));

  await act(async () => {
    canvas.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 20, clientY: 40 }),
    );
    canvas.dispatchEvent(
      new MouseEvent('pointermove', { bubbles: true, clientX: 40, clientY: 80 }),
    );
    canvas.dispatchEvent(
      new MouseEvent('pointermove', { bubbles: true, clientX: 80, clientY: 160 }),
    );
    canvas.dispatchEvent(
      new MouseEvent('pointermove', { bubbles: true, clientX: 120, clientY: 240 }),
    );
    canvas.dispatchEvent(
      new MouseEvent('pointerup', { bubbles: true, clientX: 120, clientY: 240 }),
    );
  });

  // Only pointerdown is in flight; intermediate moves are coalesced into the latest one.
  expect(named('simulator_input')).toHaveLength(1);
  slowInput = undefined;
  await act(async () => releaseDown());
  await settle();

  expect(named('simulator_input').map((call) => call.args.input)).toEqual([
    { kind: 'touch', phase: 'down', x: 40.2, y: 87.4 },
    { kind: 'touch', phase: 'move', x: 241.2, y: 524.4 },
    { kind: 'touch', phase: 'up', x: 241.2, y: 524.4 },
  ]);
});

it('waits until boot settles before opening the stream and detaches if the panel closes mid-boot', async () => {
  vi.useFakeTimers();
  try {
    devices = [iphone('A', 'Shutdown')];
    let releaseBoot!: () => void;
    slowBoot = new Promise((resolve) => (releaseBoot = resolve));

    await act(async () => root.render(<SimulatorPane active />));
    await settle();
    await act(async () => button('Start')!.click());

    // Even if a relist sees Booted while boot() is still settling, keep Starting… shown and do
    // not open a stream against an unmounted canvas.
    devices = [iphone('A', 'Booted', 1)];
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    await settle();
    expect(named('simulator_open')).toHaveLength(0);
    expect(container.querySelector('.simulator-device-controls')).toBeNull();
    expect(button('Off')).toBeNull();
    expect(container.querySelector('.simulator-loading')?.textContent).toContain('Starting');

    // Closing the panel mid-boot detaches once boot resolves instead of leaking ownership.
    await act(async () => root.render(<SimulatorPane active={false} />));
    slowBoot = undefined;
    await act(async () => releaseBoot());
    await settle();
    expect(named('simulator_detach').map((call) => call.args.udid)).toEqual(['A']);
    expect(named('simulator_open')).toHaveLength(0);
  } finally {
    vi.useRealTimers();
  }
});

it('clears cached fold angle on shutdown and external host fold changes', async () => {
  vi.useFakeTimers();
  try {
    devices = [duo('DUO')];
    await act(async () => root.render(<SimulatorPane active />));
    await settle();

    await act(async () => button('Fold')!.click());
    await act(async () => button('Half open')!.click());
    await settle();
    expect(container.querySelector('.simulator-fold-crease')).not.toBeNull();

    // External host fold change (e.g. agent folded Duo back to Closed 0°) replaces cached hinge.
    devices = [{ ...duo('DUO'), foldable: { minAngle: 0, maxAngle: 180, angle: 0 } }];
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    await settle();
    expect(container.querySelector('.simulator-fold-crease')).toBeNull();
    expect(button('Closed')!.getAttribute('aria-pressed')).toBe('true');

    // Folding again then shutting down clears the cached hinge before next start.
    await act(async () => button('Half open')!.click());
    await settle();
    expect(container.querySelector('.simulator-fold-crease')).not.toBeNull();

    await act(async () => button('Off')!.click());
    await settle();
    devices = [
      {
        ...duo('DUO'),
        state: 'Booted',
        foldable: { minAngle: 0, maxAngle: 180, angle: null },
      },
    ];
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    await settle();
    expect(container.querySelector('.simulator-fold-crease')).toBeNull();
    expect(button('Fold')!.getAttribute('data-tooltip')).toBe('Fold · Closed (0°)');
  } finally {
    vi.useRealTimers();
  }
});

const mkThread = (id: string, title: string, warp?: string): Thread =>
  ({ id, title, warp }) as Thread;
const mkWarp = (id: string, name: string): Warp => ({ id, name }) as Warp;

it('scopes selection to the viewed thread, binds manual Start in Isolated mode, and releases ownership', async () => {
  daemonIsLocal = true;
  consentState = {
    agentToolsEnabled: true,
    deviceAllowed: true,
    isolationMode: 'isolated',
    deviceIsolated: true,
  };
  devices = [iphone('OTHER-SIM', 'Booted', 5), iphone('MY-OFF-SIM', 'Shutdown')];
  ownersState = {
    'OTHER-SIM': { threadOwners: ['thread-other'], bootedByPilot: true },
  };
  const threadA = mkThread('thread-a', 'Build iOS login');
  const threadOther = mkThread('thread-other', 'Checkout flow');

  await act(async () =>
    root.render(<SimulatorPane active thread={threadA} threads={[threadA, threadOther]} />),
  );
  await settle();

  expect(container.querySelector('select')?.value).toBe('MY-OFF-SIM');

  await act(async () => button('Start')!.click());
  await settle();
  expect(named('simulator_boot').at(-1)?.args).toEqual({
    udid: 'MY-OFF-SIM',
    threadId: 'thread-a',
  });
  // Stage stays clean (no owner bar clutter when owned by this thread); Release/Assign/Take over live in Simulator settings.
  expect(container.querySelector('.simulator-owner-bar')).toBeNull();
  await act(async () => button('Display')!.click());
  expect(container.querySelector('.simulator-menu')?.textContent).toContain('Owned by this thread');

  await act(async () => button('Release iPhone MY-OFF-SIM')!.click());
  await settle();
  expect(named('simulator_release_thread').at(-1)?.args).toEqual({
    udid: 'MY-OFF-SIM',
    threadId: 'thread-a',
  });
  expect(named('simulator_shutdown')).toHaveLength(0);
  expect(container.querySelector('.simulator-menu')?.textContent).toContain('Unassigned');
  await act(async () => button('Assign iPhone MY-OFF-SIM to this thread')!.click());
  await settle();
  expect(named('simulator_claim_thread').at(-1)?.args).toEqual({
    udid: 'MY-OFF-SIM',
    threadId: 'thread-a',
  });

  // Selecting OTHER-SIM while threadOther is idle shows `(idle)` on the stage and `Take over` inside Simulator settings; when busy (`activeThreadId`), shows `In use by` without Take over.
  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'OTHER-SIM';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(container.querySelector('.simulator-owner-bar')?.textContent).toContain('(idle)');
  await act(async () => button('Display')!.click());
  expect(button('Take over iPhone OTHER-SIM')).not.toBeNull();

  ownersState = {
    ...ownersState,
    'OTHER-SIM': {
      threadOwners: ['thread-other'],
      bootedByPilot: true,
      activeThreadId: 'thread-other',
    },
  };
  await act(async () =>
    root.render(
      <SimulatorPane
        active
        thread={threadA}
        threads={[threadA, { ...threadOther, status: 'running' }]}
      />,
    ),
  );
  await settle();
  expect(container.querySelector('.simulator-owner-bar')?.textContent).toContain(
    'In use byCheckout flow',
  );
  expect(button('Take over iPhone OTHER-SIM')).toBeNull();
});

it('lets one thread drive iOS and Android with quick switcher pills and Side-by-side dual viewports', async () => {
  daemonIsLocal = true;
  consentState = {
    agentToolsEnabled: true,
    deviceAllowed: true,
    isolationMode: 'isolated',
    deviceIsolated: true,
  };
  const iosUdid = '11111111-2222-3333-4444-555555555555';
  const androidUdid = 'android:Pixel_10';
  devices = [
    iphone(iosUdid, 'Booted', 20),
    {
      udid: androidUdid,
      name: 'Pixel 10',
      runtime: 'Android API 37',
      state: 'Booted',
      uptimeSecs: 10,
    },
  ];
  ownersState = {
    [iosUdid]: { threadOwners: ['thread-cross'], bootedByPilot: true },
    [androidUdid]: { threadOwners: ['thread-cross'], bootedByPilot: true },
  };
  const crossThread = mkThread('thread-cross', 'Cross-platform parity');

  await act(async () =>
    root.render(
      <SimulatorPane
        active
        thread={crossThread}
        threads={[crossThread]}
        agentActivity={`${androidUdid}\tthread-cross\ttap`}
      />,
    ),
  );
  await settle();

  const pills = Array.from(container.querySelectorAll<HTMLButtonElement>('.simulator-thread-pill'));
  expect(pills.map((p) => p.textContent)).toEqual([
    `iOS · iPhone ${iosUdid}`,
    'Android · Pixel 10',
  ]);
  expect(container.querySelector('select')?.value).toBe(androidUdid);
  expect(container.querySelector('.simulator-agent')?.textContent).toBe(
    'This thread is using this device (tap)',
  );

  await act(async () => pills[0].click());
  await settle();
  expect(container.querySelector('select')?.value).toBe(iosUdid);

  calls.length = 0;
  await act(async () => button('Side by side')!.click());
  await settle();

  const canvases = Array.from(container.querySelectorAll<HTMLCanvasElement>('canvas'));
  expect(canvases).toHaveLength(2);
  expect(canvases.map((c) => c.getAttribute('data-slot'))).toEqual(['primary', 'secondary']);
  expect(
    named('simulator_open').some(
      (call) => call.args.udid === androidUdid && call.args.slot === 'secondary',
    ),
  ).toBe(true);

  const cols = Array.from(container.querySelectorAll('.simulator-column'));
  expect(cols[0].querySelector('button[aria-label="Back"]')).toBeNull();
  expect(cols[1].querySelector('button[aria-label="Back"]')).not.toBeNull();

  const secondarySelect = container.querySelector<HTMLSelectElement>(
    'select[aria-label="Secondary device"]',
  )!;
  const iosOptInSecondary = Array.from(secondarySelect.options).find((o) => o.value === iosUdid)!;
  expect(iosOptInSecondary.disabled).toBe(true);

  const secondIos = '99999999-2222-3333-4444-555555555555';
  devices = [...devices, iphone(secondIos, 'Booted', 5)];
  await act(async () =>
    root.render(
      <SimulatorPane
        active
        thread={crossThread}
        threads={[crossThread]}
        agentActivity={`${androidUdid}\tthread-cross\tscreenshot`}
      />,
    ),
  );
  await settle();
  calls.length = 0;
  const primarySelect = container.querySelector<HTMLSelectElement>(
    'select[aria-label="Primary device"]',
  )!;
  await act(async () => {
    primarySelect.value = secondIos;
    primarySelect.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(named('simulator_close')).toEqual([
    { command: 'simulator_close', args: { slot: 'primary' } },
  ]);

  calls.length = 0;
  await act(async () => button('Side by side')!.click());
  await settle();
  expect(named('simulator_close').some((call) => call.args.slot === 'secondary')).toBe(true);
  expect(container.querySelectorAll('canvas')).toHaveLength(1);
});

it('shows the All running roster with owner thread links, active borrower calls, Watch side by side, and isolation toggles', async () => {
  daemonIsLocal = true;
  consentState = {
    agentToolsEnabled: true,
    deviceAllowed: true,
    isolationMode: 'isolated',
    deviceIsolated: true,
    deviceSharedOverride: false,
  };
  const iosUdid = 'AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE';
  const androidUdid = 'android:Pixel_9';
  devices = [
    iphone(iosUdid, 'Booted', 30),
    {
      udid: androidUdid,
      name: 'Pixel 9',
      runtime: 'Android API 36',
      state: 'Booted',
      uptimeSecs: 15,
    },
    iphone('OFF-DEVICE', 'Shutdown'),
  ];
  ownersState = {
    [iosUdid]: { threadOwners: ['thread-a'], bootedByPilot: true },
    [androidUdid]: { threadOwners: ['thread-a'], bootedByPilot: true },
  };
  const warp = mkWarp('warp-mobile', 'Mobile');
  const threadA = mkThread('thread-a', 'Auth redesign', 'warp-mobile');
  const reviewer = { id: 'thread-rev', title: 'Reviewer', parent: 'thread-a' } as Thread;
  const selectedIds: string[] = [];

  await act(async () =>
    root.render(
      <SimulatorPane
        active
        thread={threadA}
        threads={[threadA, reviewer]}
        warps={[warp]}
        select={(id) => selectedIds.push(id)}
        agentActivity={`${iosUdid}\tthread-rev\tscreenshot`}
      />,
    ),
  );
  await settle();

  await act(async () => button('Display')!.click());
  const isolateBox = container.querySelector<HTMLInputElement>(
    'input[aria-label="Isolate simulators per thread"]',
  )!;
  const shareDeviceBox = container.querySelector<HTMLInputElement>(
    'input[aria-label="Share this device across threads"]',
  )!;
  expect(isolateBox.checked).toBe(true);
  expect(shareDeviceBox.checked).toBe(false);

  await act(async () => shareDeviceBox.click());
  await settle();
  expect(named('simulator_set_device_shared').at(-1)?.args).toEqual({
    udid: iosUdid,
    shared: true,
  });

  await act(async () => isolateBox.click());
  await settle();
  expect(named('simulator_set_isolation').at(-1)?.args).toEqual({
    isolated: false,
    udid: iosUdid,
  });

  await act(async () => button('All running simulators')!.click());
  await settle();
  const rows = Array.from(container.querySelectorAll('.simulator-roster-row'));
  expect(rows).toHaveLength(2);
  expect(rows[0].textContent).toContain('Mobile · Auth redesign (this thread)');
  expect(rows[0].textContent).toContain('Using now: Reviewer (screenshot)');

  const reviewerLink = Array.from(rows[0].querySelectorAll('button')).find(
    (b) => b.textContent === 'Reviewer',
  )!;
  await act(async () => reviewerLink.click());
  expect(selectedIds).toEqual(['thread-rev']);

  const watchBoth = Array.from(container.querySelectorAll('button')).find(
    (b) => b.textContent === 'Watch side by side',
  )!;
  await act(async () => watchBoth.click());
  await settle();
  expect(container.querySelectorAll('canvas')).toHaveLength(2);
});

it('preserves early screen geometry updates for a replacement open when a superseded open settles out of order', async () => {
  devices = [iphone('OPEN-A', 'Booted', 20), iphone('OPEN-B', 'Booted', 10)];
  let rejectOpenA!: (err: Error) => void;
  let resolveOpenB!: (value: object) => void;
  openHandler = (_args, generation) => {
    if (generation === 1) {
      return new Promise<object>((_, reject) => {
        rejectOpenA = reject;
      });
    }
    return new Promise<object>((resolve) => {
      resolveOpenB = resolve;
    });
  };

  await act(async () => root.render(<SimulatorPane active />));
  await settle();
  expect(named('simulator_open')).toHaveLength(1);

  // Switch from OPEN-B (`generation = 1`) to OPEN-A (`generation = 2`) while OPEN-B is still pending.
  const select = container.querySelector('select')!;
  await act(async () => {
    select.value = 'OPEN-A';
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await settle();
  expect(named('simulator_open')).toHaveLength(2);

  // Superseded OPEN-A rejects AFTER OPEN-B started, and then an early `simulator-screen` event
  // arrives for OPEN-B (`generation = 2`) before OPEN-B's `simulator_open` resolves with stale COVER.
  await act(async () => rejectOpenA(new Error('simulator open was superseded')));
  await settle();
  await screenChanged(2, INNER);
  await act(async () => resolveOpenB({ ...COVER, generation: 2 }));
  await settle();

  // Touch mapping must use INNER (`widthPt: 951, heightPt: 669`), proving OPEN-A's rejection did
  // not flip `awaitingOpenRef` or clear OPEN-B's buffered `earlyScreens` entry!
  const canvas = container.querySelector('canvas')!;
  canvas.setPointerCapture = () => {};
  vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
    left: 0,
    top: 0,
    width: 951,
    height: 669,
    right: 951,
    bottom: 669,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  });
  await act(async () => {
    canvas.dispatchEvent(
      new PointerEvent('pointerdown', {
        bubbles: true,
        pointerId: 1,
        button: 0,
        clientX: 900,
        clientY: 600,
      }),
    );
  });
  await settle();
  expect(named('simulator_input').at(-1)?.args).toEqual({
    generation: 2,
    input: { kind: 'touch', phase: 'down', x: 900, y: 600 },
  });
});
