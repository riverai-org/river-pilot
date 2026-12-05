// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { HostChip, type AttachState } from '../src/HostChip';
import { setHostsForTest } from '../src/hosts';
import { StatusLine, StatusSlot } from '../src/StatusSlot';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ backend: vi.fn(async () => ({})) }));

let container: HTMLDivElement;
let root: Root;
let style: HTMLStyleElement;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  style.remove();
  setHostsForTest({});
  vi.unstubAllGlobals();
});

const still = (element: Element | null) =>
  ['', 'none'].includes(getComputedStyle(element!).animation);

it('changes the status slot in place, with no fade and no second layer', async () => {
  const render = (status: 'working' | 'answer') =>
    act(async () =>
      root.render(
        <StatusSlot status={status} timing={null}>
          <StatusLine status={status} />
        </StatusSlot>,
      ),
    );
  await render('working');
  const layer = container.querySelector('.status-layer');
  await render('answer');
  expect(container.querySelectorAll('.status-layer')).toHaveLength(1);
  expect(container.querySelector('.status-layer')).toBe(layer);
  expect(container.querySelector('.status-layer')?.textContent).toBe('Waiting for your answer');
  expect(still(layer)).toBe(true);
});

it('changes the host chip label in place, with no fade', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [],
    config: { defaultHost: '', hosts: [] },
  });
  const render = (attach: AttachState) =>
    act(async () =>
      root.render(
        <HostChip attach={attach} refreshAll={vi.fn()} openHosts={vi.fn()}>
          {null}
        </HostChip>,
      ),
    );
  await render({ state: 'local' });
  const text = container.querySelector('.host-chip-text');
  expect(text?.textContent).toBe('studio-mini');
  await render({ state: 'connecting', host: 'vm-ada', attempts: 1 });
  expect(container.querySelector('.host-chip-text')).toBe(text);
  expect(text?.textContent).toBe('vm-ada · connecting');
  expect(still(text)).toBe(true);
});
