// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RecordPane, STRIP_HINT_WAIT } from '../src/RecordPane';
import { defaultConfig, type Thread } from '../src/types';
import type { WorkspaceState } from '../src/workspace';

// The card itself places itself by the window's layout, which jsdom has none of.
vi.mock('../src/ChiefHint', () => ({
  ChiefHint: ({ children }: { children: React.ReactNode }) => (
    <div className="hint-card">{children}</div>
  ),
}));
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
        takeover
        placePane={() => {}}
        roomForSidebar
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

const shown = () => container.querySelector('.hint-card strong')?.textContent ?? null;
const pass = (ms: number) => act(async () => vi.advanceTimersByTime(ms));

it('shows a new user the strip’s hints only after a while, the sidebar one a while after', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  // The Chief of Staff's hint comes first.
  localStorage.setItem('river-pilot-chief-hint', 'seen');
  await render();
  expect(shown()).toBeNull();
  await pass(STRIP_HINT_WAIT - 1000);
  expect(shown()).toBeNull();
  await pass(1000);
  expect(shown()).toBe('Open things as tabs');
  await act(async () =>
    [...container.querySelectorAll<HTMLButtonElement>('.hint-card button')]
      .find((button) => button.textContent === 'Got it')!
      .click(),
  );
  expect(shown()).toBeNull();
  await pass(STRIP_HINT_WAIT - 1000);
  expect(shown()).toBeNull();
  await pass(1000);
  expect(shown()).toBe('Prefer a sidebar?');
  vi.useRealTimers();
});

it('keeps the wait across launches', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  localStorage.setItem('river-pilot-chief-hint', 'seen');
  await render();
  await pass(STRIP_HINT_WAIT / 2);
  await act(async () => root.unmount());
  root = createRoot(container);
  await render();
  expect(shown()).toBeNull();
  await pass(STRIP_HINT_WAIT / 2);
  expect(shown()).toBe('Open things as tabs');
  vi.useRealTimers();
});

it('waits for the Chief of Staff’s hint', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  await render();
  await pass(STRIP_HINT_WAIT * 3);
  expect(shown()).toBeNull();
  vi.useRealTimers();
});
