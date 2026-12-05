// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { setHostsForTest } from '../src/hosts';
import { CYCLE_HOST, HostSegment, NEW_THREAD_ON, type NewThreadOn } from '../src/HostSegment';
import { defaultConfig, type Thread } from '../src/types';

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

const thread = { id: 'empty', host: 'mac', untitled: true } as Thread;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  setHostsForTest({
    self: { id: 'mac', name: 'ada-mbp' },
    hosts: [
      { id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 72 },
      { id: 'old', name: 'old-box', state: 'incompatible' },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-ada', workspace: '/home/ada', command: [] },
        { name: 'old-box', workspace: '/home/ada', command: [] },
      ],
    },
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

const render = (props: Partial<Thread> = {}) =>
  act(() => root.render(<HostSegment thread={{ ...thread, ...props }} config={defaultConfig} />));
const chip = () => container.querySelector<HTMLButtonElement>('button[aria-label="Host"]')!;
const menu = () => container.querySelector('[role="menu"]');
const items = () => [...container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')];
const key = (key: string) =>
  act(() =>
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })),
  );

it('opens a menu of every host on click without changing the host', () => {
  render();
  const before = chip();
  act(() => chip().click());
  expect(chip().getAttribute('aria-expanded')).toBe('true');
  expect(
    items().map((item) => [
      item.dataset.host,
      item.getAttribute('aria-checked'),
      item.getAttribute('aria-disabled'),
      item.querySelector('.host-menu-detail')!.textContent,
    ]),
  ).toEqual([
    ['ada-mbp', 'true', null, ''],
    ['vm-ada', 'false', null, '72 ms'],
    ['old-box', 'false', null, 'needs update'],
  ]);
  expect(menu()!.querySelector('.host-menu-note')!.textContent).toMatch(/stays on its host/);
  expect(document.activeElement).toBe(items()[0]);
  expect(chip()).toBe(before);
  expect(chip().textContent).toMatch(/ada-mbp/);
});

it('asks to run this thread on another host, by pointer or keyboard, without changing it here', () => {
  const asked: string[] = [];
  const listener = (event: Event) => {
    const { host, thread: id } = (event as CustomEvent<NewThreadOn>).detail;
    expect(id).toBe(thread.id);
    asked.push(host);
  };
  window.addEventListener(NEW_THREAD_ON, listener);
  try {
    render();
    const before = chip();
    act(() => chip().click());
    act(() => items()[1].click());
    expect(menu()).toBeNull();
    expect(asked).toEqual(['vm-ada']);
    act(() => chip().click());
    key('End');
    expect(document.activeElement).toBe(items()[2]);
    key('ArrowDown');
    expect(document.activeElement).toBe(items()[0]);
    key('ArrowUp');
    expect(document.activeElement).toBe(items()[2]);
    key('Enter');
    expect(menu()).toBeNull();
    expect(asked).toEqual(['vm-ada', 'old-box']);
    act(() => chip().click());
    key('Home');
    key('Enter');
    expect(menu()).toBeNull();
    expect(asked, 'the current host only closes the menu').toEqual(['vm-ada', 'old-box']);
    expect(document.activeElement).toBe(chip());
    expect(chip()).toBe(before);
    expect(chip().textContent).toMatch(/ada-mbp/);
  } finally {
    window.removeEventListener(NEW_THREAD_ON, listener);
  }
});

it('closes on Escape and on the current host', () => {
  render();
  act(() => chip().click());
  key('Escape');
  expect(menu()).toBeNull();
  expect(document.activeElement).toBe(chip());
  act(() => chip().click());
  act(() => items()[0].click());
  expect(menu()).toBeNull();
});

it('opens from the cycle-host key for its own thread only', () => {
  render();
  act(() => {
    window.dispatchEvent(new CustomEvent(CYCLE_HOST, { detail: 'another' }));
  });
  expect(menu()).toBeNull();
  act(() => {
    window.dispatchEvent(new CustomEvent(CYCLE_HOST, { detail: thread.id }));
  });
  expect(menu()).not.toBeNull();
  expect(document.activeElement).toBe(items()[0]);
});

it('takes the cycle-host key only where it opens a menu, so only then does it count', () => {
  const cycle = (detail: string) => {
    const event = new CustomEvent(CYCLE_HOST, { detail, cancelable: true });
    act(() => {
      window.dispatchEvent(event);
    });
    return event.defaultPrevented;
  };
  render();
  expect(cycle('another')).toBe(false);
  expect(cycle(thread.id)).toBe(true);
  act(() => root.unmount());
  root = createRoot(container);
  // This machine alone: no host to choose, so no menu.
  setHostsForTest({
    self: { id: 'mac', name: 'ada-mbp' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  render();
  expect(menu()).toBeNull();
  expect(cycle(thread.id)).toBe(false);
  expect(menu()).toBeNull();
});

it("draws the host button's dot from the same link state as the status-bar chip", () => {
  const dot = () => chip().querySelector('.status-dot')!.className;
  const vm = (link: object) =>
    setHostsForTest({
      self: { id: 'mac', name: 'ada-mbp' },
      hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 72, synced: true, ...link }],
      config: {
        defaultHost: '',
        hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }],
      },
    });
  vm({});
  render({ host: 'vm' });
  expect(dot()).toBe('status-dot connected');
  vm({ data: 'up', quietSince: '2026-11-05T22:00:00Z' });
  render({ host: 'vm' });
  expect(dot()).toBe('status-dot connecting');
  vm({ data: 'down' });
  render({ host: 'vm' });
  expect(dot()).toBe('status-dot connecting');
});
