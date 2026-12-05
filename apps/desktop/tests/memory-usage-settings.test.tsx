// @vitest-environment jsdom
import { act, StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { report } from '../src/report';
import { DaemonCapabilities } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import {
  formatBytes,
  MEMORY_POLL_MS,
  memoryBar,
  MemoryUsageSettings,
  PROCESS_MEMORY,
} from '../src/MemoryUsageSettings';
import type { MemoryReading, ProcessMemory } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn() }));

const GB = 1024 ** 3;

const reading = (minute: number, rssBytes: number, swapBytes?: number) =>
  ({
    at: new Date(Date.UTC(2026, 10, 23, 8, minute)).toISOString(),
    rssBytes,
    swapBytes,
  }) satisfies MemoryReading;

const memory = (rssBytes: number, swapBytes = 0): ProcessMemory => ({
  now: reading(30, rssBytes, swapBytes),
  machine: {
    totalBytes: 14 * GB,
    availableBytes: 9 * GB,
    swapTotalBytes: 18 * GB,
    swapFreeBytes: 17 * GB,
  },
});

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  setHostsForTest({});
  vi.useRealTimers();
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const render = (capabilities: string[]) =>
  act(async () =>
    root.render(
      <StrictMode>
        <DaemonCapabilities.Provider value={capabilities}>
          <MemoryUsageSettings />
        </DaemonCapabilities.Provider>
      </StrictMode>,
    ),
  );

it('formats bytes in the largest unit that keeps them at or above one', () => {
  expect(formatBytes(512)).toBe('512 B');
  expect(formatBytes(1536)).toBe('1.5 KB');
  expect(formatBytes(17.2 * GB)).toBe('17.2 GB');
  expect(formatBytes(150 * 1024 ** 2)).toBe('150 MB');
});

it("draws the machine's RAM and swap as one track: River Pilot's RAM, River Pilot's swap, everything else", () => {
  const shares = (memory: ProcessMemory) =>
    memoryBar(memory)?.segments.map((segment) => [segment.key, segment.bytes / GB]);
  // 14 GB of RAM with 5 GB in use, 18 GB of swap with 1 GB in use.
  expect(memoryBar(memory(3 * GB, GB))?.capacity).toBe(32 * GB);
  expect(shares(memory(3 * GB, GB))).toEqual([
    ['river-pilot-ram', 3],
    ['river-pilot-swap', 1],
    ['other', 2],
  ]);
  // Resident pages the system counts as available never push River Pilot past what is in use.
  expect(shares(memory(6 * GB))).toEqual([
    ['river-pilot-ram', 5],
    ['river-pilot-swap', 0],
    ['other', 1],
  ]);
});

it("reads this daemon's memory and each linked host's that reports it", async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'Laptop' },
    hosts: [
      {
        id: 'vm',
        name: 'eda-vm',
        state: 'connected',
        daemon: { capabilities: [PROCESS_MEMORY] },
      },
      { id: 'old', name: 'old-vm', state: 'connected', daemon: { capabilities: [] } },
      {
        id: 'away',
        name: 'away-vm',
        state: 'reconnecting',
        daemon: { capabilities: [PROCESS_MEMORY] },
      },
    ],
  });
  vi.mocked(backend).mockImplementation(async (_method, params) =>
    'host' in params ? memory(3 * GB, GB) : memory(200 * 1024 ** 2),
  );
  await render([PROCESS_MEMORY]);
  expect(vi.mocked(backend).mock.calls.map(([method, params]) => [method, params])).toEqual(
    expect.arrayContaining([
      ['process_memory', {}],
      ['process_memory', { host: 'vm' }],
    ]),
  );
  expect(
    vi
      .mocked(backend)
      .mock.calls.every(([, params]) => !('host' in params) || params.host === 'vm'),
  ).toBe(true);
  const daemons = [...container.querySelectorAll('.memory-usage-daemon')];
  expect(daemons.map((daemon) => daemon.querySelector('strong')?.textContent)).toEqual([
    'Laptop',
    'eda-vm',
  ]);
  const legend = daemons[1].querySelector('.memory-legend')?.textContent;
  expect(legend).toContain('River Pilot in RAM 3.0 GB');
  expect(legend).toContain('River Pilot in swap 1.0 GB');
  expect(legend).toContain('Other 2.0 GB');
  expect(daemons[1].textContent).toContain('Free: 9.0 GB of 14.0 GB RAM, 17.0 GB of 18.0 GB swap');
  const segments = [...daemons[1].querySelectorAll<HTMLElement>('.memory-bar span')];
  expect(segments.map((segment) => segment.style.width)).toEqual(
    [3, 1, 2].map((gigabytes) => `${(gigabytes / 32) * 100}%`),
  );
  expect(container.querySelector('button')).toBeNull();
});

it("draws a Mac daemon's bar, which reports no swap of its own", async () => {
  setHostsForTest({ self: { id: 'mac', name: 'Laptop' } });
  vi.mocked(backend).mockResolvedValue({ ...memory(3 * GB), now: reading(30, 3 * GB) });
  await render([PROCESS_MEMORY]);
  const daemon = container.querySelector('.memory-usage-daemon')!;
  const segments = [...daemon.querySelectorAll<HTMLElement>('.memory-bar span')];
  expect(segments.map((segment) => segment.style.width)).toEqual(
    [3, 0, 3].map((gigabytes) => `${(gigabytes / 32) * 100}%`),
  );
  expect(daemon.textContent).toContain('River Pilot in RAM 3.0 GB');
  expect(daemon.textContent).not.toContain('River Pilot in swap');
  expect(daemon.textContent).toContain('Free: 9.0 GB of 14.0 GB RAM, 17.0 GB of 18.0 GB swap');
});

it("draws a Mac daemon's footprint, not its resident size, where it reports one", async () => {
  setHostsForTest({ self: { id: 'mac', name: 'Laptop' } });
  vi.mocked(backend).mockResolvedValue({
    ...memory(3 * GB),
    now: { ...reading(30, 3 * GB), footprintBytes: GB / 2 },
  });
  await render([PROCESS_MEMORY]);
  const daemon = container.querySelector('.memory-usage-daemon')!;
  const segments = [...daemon.querySelectorAll<HTMLElement>('.memory-bar span')];
  expect(segments.map((segment) => segment.style.width)).toEqual(
    [0.5, 0, 5.5].map((gigabytes) => `${(gigabytes / 32) * 100}%`),
  );
  expect(daemon.textContent).toContain('River Pilot in RAM 512 MB');
  expect(daemon.textContent).toContain('Other 5.5 GB');
});

it('reads again each minute', async () => {
  vi.useFakeTimers();
  setHostsForTest({ self: { id: 'mac', name: 'Laptop' } });
  vi.mocked(backend).mockResolvedValue(memory(GB));
  await render([PROCESS_MEMORY]);
  const reads = vi.mocked(backend).mock.calls.length;
  await act(async () => vi.advanceTimersByTime(MEMORY_POLL_MS));
  expect(backend).toHaveBeenCalledTimes(reads + 1);
  expect(backend).toHaveBeenLastCalledWith('process_memory', {});
});

it('reports a failed read and says the daemon could not be read, without the raw error', async () => {
  setHostsForTest({ self: { id: 'mac', name: 'Laptop' } });
  const failure = new Error('the daemon did not answer');
  vi.mocked(backend).mockRejectedValue(failure);
  await render([PROCESS_MEMORY]);
  expect(report).toHaveBeenCalledWith(failure);
  const daemon = container.querySelector('.memory-usage-daemon')!;
  expect(daemon.textContent).toContain('Could not read this daemon’s memory.');
  expect(daemon.textContent).not.toContain('did not answer');
  expect(daemon.querySelector('[role="alert"]')).toBeNull();
});

it('shows no daemon when its own cannot report, since linked hosts are asked through it', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'Laptop' },
    hosts: [
      { id: 'vm', name: 'eda-vm', state: 'connected', daemon: { capabilities: [PROCESS_MEMORY] } },
    ],
  });
  await render([]);
  expect(container.querySelector('.memory-usage-daemon')).toBeNull();
  expect(container.textContent).toContain('does not report its memory');
  expect(backend).not.toHaveBeenCalled();
});

it('marks a reading as old once a later read fails', async () => {
  vi.useFakeTimers();
  setHostsForTest({ self: { id: 'mac', name: 'Laptop' } });
  vi.mocked(backend).mockResolvedValue(memory(GB));
  await render([PROCESS_MEMORY]);
  const daemon = container.querySelector('.memory-usage-daemon')!;
  expect(daemon.textContent).not.toContain('Could not read it again');
  vi.mocked(backend).mockRejectedValue(new Error('the daemon did not answer'));
  await act(async () => vi.advanceTimersByTime(MEMORY_POLL_MS));
  expect(daemon.textContent).toContain('River Pilot in RAM 1.0 GB');
  expect(daemon.textContent).toContain('Could not read it again; this is from');
});
