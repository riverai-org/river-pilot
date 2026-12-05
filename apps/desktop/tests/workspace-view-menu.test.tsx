// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Thread } from '../src/types';
import type { WorkspaceState } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
const { revealItemInDir } = vi.hoisted(() => ({ revealItemInDir: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn(() => new Promise(() => {})),
  act: vi.fn(() => new Promise(() => {})),
  isLinkError: () => false,
}));

const thread: Thread = {
  id: 'owner',
  title: 'Owner',
  cwd: '/repo',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};
let container: HTMLDivElement;
let root: Root;

async function render(config = defaultConfig) {
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        // The views menu opens from the title bar, which the pane fills through this.
        actionsTarget={document.body as HTMLDivElement}
        config={config}
        warps={[]}
        threads={[thread]}
        reveal={() => {}}
        thread={thread}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  localStorage.clear();
  const workspace: WorkspaceState = {
    tabs: [{ id: 'scratchpad', kind: 'scratchpad' }],
    active: 'scratchpad',
    document: '',
  };
  localStorage.setItem('river-pilot-workspace-owner', JSON.stringify(workspace));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const views = ['Instructions', 'Scratchpad', 'Work Log', 'Plans', 'Status board'];
const chevron = () => document.querySelector<HTMLButtonElement>('button[aria-label="Views"]')!;
const items = () => [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
const item = (label: string) => items().find((item) => item.textContent?.startsWith(label))!;
const activeTab = () =>
  container.querySelector('[data-tab] [role="tab"][aria-selected="true"]')?.textContent;
const key = (key: string) =>
  act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
  });

it('opens views from the header menu, not from a row of icons, and marks the open one', async () => {
  await render();
  const header = container.querySelector('.workspace-header')!;
  for (const label of views) expect(header.querySelector(`[aria-label="${label}"]`)).toBeNull();
  // An open view's tab leads with the view's icon.
  expect(header.querySelector('[role="tab"] svg')).not.toBeNull();
  await act(async () => chevron().click());
  expect(document.querySelector('[role="menu"]')?.getAttribute('aria-label')).toBe('Views');
  for (const label of views) expect(item(label), label).toBeDefined();
  expect(item('Scratchpad').getAttribute('aria-current')).toBe('true');
  expect(item('Plans').hasAttribute('aria-current')).toBe(false);
  await act(async () => item('Plans').click());
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(activeTab()).toBe('Plans');
  await act(async () => chevron().click());
  expect(item('Plans').getAttribute('aria-current')).toBe('true');
  expect(item('Scratchpad').hasAttribute('aria-current')).toBe(false);
});

it('leaves pull requests to the sidebar, and lists Memory only while Settings turns it on', async () => {
  const memory = (enabled: boolean) => ({
    ...defaultConfig,
    memory: {
      enabled,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  });
  await render(memory(false));
  await act(async () => chevron().click());
  expect(item('PRs')).toBeUndefined();
  expect(item('Memory')).toBeUndefined();
  await act(async () => chevron().click());
  await render(memory(true));
  await act(async () => chevron().click());
  expect(item('Memory')).toBeDefined();
});

it('never shows or lands on a tab whose view is off, and keeps it saved', async () => {
  const memory = (enabled: boolean) => ({
    ...defaultConfig,
    memory: {
      enabled,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  });
  // Saved by a build before the PRs view left, and with Memory on: closing Plans lands on neither.
  localStorage.setItem(
    `river-pilot-workspace-${thread.id}`,
    JSON.stringify({
      tabs: [
        { id: 'prs', kind: 'prs' },
        { id: 'memory', kind: 'memory' },
        { id: 'plans', kind: 'plans' },
      ],
      active: 'memory',
      document: '',
    }),
  );
  await render(memory(false));
  const tabs = () =>
    [...container.querySelectorAll('[data-tab] [role="tab"]')].map((tab) => tab.textContent);
  expect(tabs()).toEqual(['Plans']);
  expect(activeTab()).toBeUndefined();
  // A middle click closes a tab, as its close button does.
  await act(async () =>
    container
      .querySelector('[role="tab"]')!
      .dispatchEvent(new MouseEvent('auxclick', { button: 1, bubbles: true })),
  );
  expect(tabs()).toEqual([]);
  // Turned off while its tab is open, Memory takes the tab with it.
  await render(memory(true));
  // The empty pane offers each view in a row, as the strip's "+" does in its menu.
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.workspace-empty [aria-label="Memory"]')!.click(),
  );
  expect(activeTab()).toBe('Memory');
  await render(memory(false));
  expect(tabs()).toEqual([]);
  expect(container.querySelector('.workspace-empty')).not.toBeNull();
});

it('works from the keyboard: opens on the current view, arrows move, Enter opens, Escape closes', async () => {
  await render();
  chevron().focus();
  await act(async () => chevron().click());
  expect(document.activeElement).toBe(item('Scratchpad'));
  await key('ArrowDown');
  expect(document.activeElement).toBe(item('Work Log'));
  await key('Enter');
  expect(activeTab()).toBe('Work Log');
  expect(document.querySelector('[role="menu"]')).toBeNull();
  await act(async () => chevron().click());
  await key('Escape');
  expect(document.querySelector('[role="menu"]')).toBeNull();
  expect(document.activeElement).toBe(chevron());
});

it('closes the menu when its chevron is pressed again', async () => {
  await render();
  // A real press: each event in its own task, so what one does is on screen before the next.
  const press = async (element: HTMLElement) => {
    for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup'])
      await act(async () =>
        element.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true })),
      );
    await act(async () => element.click());
  };
  await press(chevron());
  expect(chevron().getAttribute('aria-expanded')).toBe('true');
  await press(chevron());
  expect(chevron().getAttribute('aria-expanded')).toBe('false');
  expect(document.querySelector('[role="menu"]')).toBeNull();
});

it('puts the document view switch in a row beneath the tabs, and colours plan tabs', async () => {
  localStorage.setItem(
    `river-pilot-workspace-${thread.id}`,
    JSON.stringify({
      tabs: [
        { id: 'scratchpad', kind: 'scratchpad' },
        { id: 'plan:saved', kind: 'plan', threadId: thread.id, artifactId: 'saved' },
        { id: `new-plan:${thread.id}`, kind: 'new-plan', threadId: thread.id },
      ],
      active: `new-plan:${thread.id}`,
      document: '',
    }),
  );
  await render();
  const header = container.querySelector('.workspace-header')!;
  const toolbar = container.querySelector('[role="group"][aria-label="Document actions"]')!;
  const views = container.querySelector('[role="group"][aria-label="Document view"]')!;
  expect(views).not.toBeNull();
  expect(header.contains(views)).toBe(false);
  expect(toolbar.contains(views)).toBe(true);
  expect(header.nextElementSibling).toBe(toolbar);
  const tab = (id: string) => document.getElementById(`tab-${id}`)!.parentElement!;
  expect(tab('plan:saved').classList.contains('plan-tab')).toBe(true);
  expect(tab('plan:saved').classList.contains('brief-tab')).toBe(false);
  expect(tab(`new-plan:${thread.id}`).classList.contains('plan-tab')).toBe(true);
  expect(tab(`new-plan:${thread.id}`).classList.contains('brief-tab')).toBe(false);
  expect(tab('scratchpad').classList.contains('plan-tab')).toBe(false);
  expect(tab('scratchpad').classList.contains('brief-tab')).toBe(false);
});

it('reveals the open file from Reveal in Finder in the document actions row', async () => {
  localStorage.setItem(
    'river-pilot-workspace-owner',
    JSON.stringify({
      tabs: [
        {
          id: 'file:/repo/data.bin',
          kind: 'external',
          path: '/repo/data.bin',
          cwd: '/repo',
          host: null,
          reason: 'binary',
        },
      ],
      active: 'file:/repo/data.bin',
      document: '',
    }),
  );
  await render();
  const actions = container.querySelector('[role="group"][aria-label="Document actions"]')!;
  await act(async () =>
    actions.querySelector<HTMLButtonElement>('[aria-label="Reveal in Finder"]')!.click(),
  );
  expect(revealItemInDir).toHaveBeenCalledWith('/repo/data.bin');
});
