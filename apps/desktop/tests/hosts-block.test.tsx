// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { hostsSnapshot, setHostsForTest } from '../src/hosts';
import { HostsBlock } from '../src/HostsBlock';
import { NeedsYou } from '../src/NeedsYou';
import type { Thread } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn(), workflow: vi.fn(), act: vi.fn() }));

let container: HTMLDivElement;
let root: Root;

const threads = [
  { id: 'a', host: 'mac', status: 'running', placement: 'active' },
  { id: 'b', status: 'waiting', placement: 'active' },
  { id: 'c', host: 'vm', status: 'idle', placement: 'active' },
  { id: 'd', host: 'vm', status: 'idle', placement: 'retired' },
] as Thread[];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 41, synced: true }],
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }] },
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const table = () =>
  [...container.querySelectorAll('.hosts-block tr')].map((row) =>
    [...row.children].map((cell) => cell.textContent),
  );

it('names the local host as the daemon reports it, with localhost for latency, one value per column', () => {
  act(() => root.render(<HostsBlock threads={threads} />));
  const [header, local, peer] = table();
  expect(header).toHaveLength(6);
  expect(local).toEqual([hostsSnapshot().self.name, 'localhost', '1', '0', '1', '2']);
  expect(peer).toEqual(['vm-ada', '41 ms', '0', '1', '0', '1']);
});

it('counts a delegating thread as idle, not running, as the status board totals do', () => {
  const working = [
    { id: 'r', host: 'vm', status: 'running', placement: 'active' },
    { id: 'd', host: 'vm', status: 'delegating', placement: 'active' },
  ] as Thread[];
  act(() => root.render(<HostsBlock threads={working} />));
  expect(table()[2]).toEqual(['vm-ada', '41 ms', '1', '1', '0', '2']);
});

it('heads Hosts and Needs you with the same heading', () => {
  act(() =>
    root.render(
      <>
        <HostsBlock threads={threads} />
        <NeedsYou
          needs={[]}
          threads={[]}
          warps={[]}
          showEmpty
          openThread={vi.fn()}
          filesOf={() => ({ host: null, openDocument: vi.fn() })}
          fail={vi.fn()}
        />
      </>,
    ),
  );
  const shape = (section: string) => {
    const heading = container.querySelector(`${section} > h2`)!;
    return [
      heading.className,
      [...heading.querySelectorAll('*')].map((element) => element.className),
    ];
  };
  expect(shape('.hosts-block')).toEqual(shape('.needs-human'));
  const hosts = container.querySelector<HTMLButtonElement>('.hosts-block .section-toggle')!;
  act(() => hosts.click());
  expect(hosts.getAttribute('aria-expanded')).toBe('false');
  expect(container.querySelector('.hosts-block table')).toBeNull();
  expect(hosts.querySelectorAll('.status-dot')).toHaveLength(2);
});

it('shows an unreachable host in its own row, dimmed, with the state in the latency column', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'reconnecting', since: '2026-11-04T20:00:00Z' }],
  });
  act(() =>
    root.render(
      <HostsBlock
        threads={threads}
        unreachable={[{ name: 'vm-ada', error: 'vm-ada is offline' }]}
      />,
    ),
  );
  const row = container.querySelector<HTMLTableRowElement>('tr[data-host="vm-ada"]')!;
  expect(row.classList.contains('down')).toBe(true);
  expect(row.querySelector('.status-dot')!.classList.contains('failed')).toBe(true);
  expect(row.children[1].textContent).toBe('unreachable');
  expect((row.children[1] as HTMLElement).title).toContain('offline since');
  expect(container.querySelector('tr[data-host="studio-mini"]')!.classList.contains('down')).toBe(
    false,
  );
});

it('keeps a live host connected with its counts when only its status page is late', () => {
  act(() =>
    root.render(
      <HostsBlock
        threads={threads}
        unreachable={[{ name: 'vm-ada', error: 'vm-ada answered too late' }]}
      />,
    ),
  );
  const row = container.querySelector<HTMLTableRowElement>('tr[data-host="vm-ada"]')!;
  expect(row.classList.contains('down')).toBe(false);
  expect(row.querySelector('.status-dot')!.classList.contains('connected')).toBe(true);
  expect([...row.children].map((cell) => cell.textContent)).toEqual([
    'vm-ada',
    '41 ms · stats pending',
    '0',
    '1',
    '0',
    '1',
  ]);
  expect((row.children[1] as HTMLElement).title).toBe('vm-ada answered too late');
});

it('gives a host with no configured row, such as an inbound peer, its own unreachable row from its threads alone', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      ...hostsSnapshot().hosts,
      { id: 'laptop-id', name: 'laptop', state: 'reconnecting', inbound: true },
    ],
  });
  const render = (unreachable: { name: string; host?: string; error: string }[]) =>
    act(() =>
      root.render(
        <HostsBlock
          threads={[
            ...threads,
            { id: 'e', host: 'laptop-id', status: 'idle', placement: 'active' } as Thread,
          ]}
          unreachable={unreachable}
        />,
      ),
    );
  render([]);
  const before = container.querySelector('tr[data-host="laptop"]');
  expect(before).not.toBeNull();
  render([{ name: 'laptop', host: 'laptop-id', error: 'laptop is offline' }]);
  expect(container.querySelector('tr[data-host="laptop"]')).toBe(before);
  expect(table().map((row) => row.slice(0, 2))).toEqual([
    ['Host', 'Latency'],
    [hostsSnapshot().self.name, 'localhost'],
    ['vm-ada', '41 ms'],
    ['laptop', 'unreachable'],
  ]);
  expect(table().at(-1)!.at(-1)).toBe('1');
  const row = container.querySelector<HTMLTableRowElement>('tr[data-host="laptop"]')!;
  expect(row.classList.contains('down')).toBe(true);
  expect((row.children[1] as HTMLElement).title).toBe('laptop is offline');
});

it('lists no row for a gone host whose threads here are all retired or deleted, and keeps an offline configured host', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [{ id: 'vm', name: 'vm-ada', state: 'reconnecting', since: '2026-11-04T20:00:00Z' }],
  });
  act(() =>
    root.render(
      <HostsBlock
        threads={[
          ...threads,
          { id: 'g1', host: 'gone-id', status: 'idle', placement: 'retired' } as Thread,
          {
            id: 'g2',
            host: 'gone-id',
            status: 'idle',
            placement: 'active',
            deleted: true,
          } as Thread,
        ]}
        unreachable={[{ name: 'gone-id', host: 'gone-id', error: 'not linked to this daemon' }]}
      />,
    ),
  );
  expect(table().map((row) => row.slice(0, 2))).toEqual([
    ['Host', 'Latency'],
    [hostsSnapshot().self.name, 'localhost'],
    ['vm-ada', 'unreachable'],
  ]);
});

it('gives a connected inbound peer its row from its link and marks a failed status page in place', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      ...hostsSnapshot().hosts,
      {
        id: 'laptop-id',
        name: 'laptop',
        state: 'connected',
        rttMs: 7,
        synced: true,
        inbound: true,
      },
    ],
  });
  const render = (unreachable: { name: string; host?: string; error: string }[]) =>
    act(() => root.render(<HostsBlock threads={threads} unreachable={unreachable} />));
  render([]);
  const before = container.querySelector('tr[data-host="laptop"]');
  expect(before).not.toBeNull();
  expect(table().at(-1)!.slice(0, 2)).toEqual(['laptop', '7 ms']);
  render([{ name: 'laptop', host: 'laptop-id', error: 'laptop answered too late' }]);
  const row = container.querySelector<HTMLTableRowElement>('tr[data-host="laptop"]')!;
  expect(row).toBe(before);
  expect(row.children[1].textContent).toBe('7 ms · stats pending');
  expect((row.children[1] as HTMLElement).title).toBe('laptop answered too late');
});

it('keeps two inbound peers with the same name apart by host id', () => {
  setHostsForTest({
    ...hostsSnapshot(),
    hosts: [
      ...hostsSnapshot().hosts,
      { id: 'laptop-a', name: 'laptop', state: 'connected', rttMs: 7, synced: true, inbound: true },
      { id: 'laptop-b', name: 'laptop', state: 'connected', rttMs: 9, synced: true, inbound: true },
    ],
  });
  act(() =>
    root.render(
      <HostsBlock
        threads={
          [
            { id: 'x', host: 'laptop-a', status: 'running', placement: 'active' },
            { id: 'y', host: 'laptop-b', status: 'idle', placement: 'active' },
            { id: 'z', host: 'laptop-b', status: 'idle', placement: 'active' },
          ] as Thread[]
        }
        unreachable={[{ name: 'laptop', host: 'laptop-b', error: 'laptop answered too late' }]}
      />,
    ),
  );
  const rows = [...container.querySelectorAll<HTMLTableRowElement>('tr[data-host="laptop"]')];
  expect(rows.map((row) => [...row.children].map((cell) => cell.textContent))).toEqual([
    ['laptop', '7 ms', '1', '0', '0', '1'],
    ['laptop', '9 ms · stats pending', '0', '2', '0', '2'],
  ]);
  expect((rows[0].children[1] as HTMLElement).title).toBe('');
  expect((rows[1].children[1] as HTMLElement).title).toBe('laptop answered too late');
});
