// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { open } from '@tauri-apps/plugin-dialog';
import { workflow } from '../src/api';
import { ChangeWorkspace } from '../src/ChangeWorkspace';
import { RecordPane } from '../src/RecordPane';
import { StatusBar } from '../src/StatusBar';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: () => ({ index: undefined, error: '', retry: () => {} }),
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));
vi.mock('../src/api', () => ({ workflow: vi.fn(), backend: vi.fn(() => new Promise(() => {})) }));

let container: HTMLDivElement;
let root: Root;
const close = vi.fn();
const thread: Thread = {
  id: 'existing-thread',
  title: 'Keep this conversation',
  cwd: '/local/project',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: 'Keep these instructions',
  placement: 'active',
  hold: '',
  position: 0,
  draft: 'Keep this draft',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

async function render(value: Thread = thread) {
  await act(async () =>
    root.render(<ChangeWorkspace key={value.id} thread={value} close={close} />),
  );
}
const input = (label: string) =>
  document.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!;
const button = (text: string) =>
  [...document.querySelectorAll('button')].find((item) => item.textContent === text)!;
async function type(label: string, value: string) {
  await act(async () => {
    const field = input(label);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function submit() {
  await act(async () => {
    document
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  vi.mocked(workflow).mockResolvedValue(undefined);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('opens the retarget dialog from the workspace menu without opening a local picker', async () => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: vi.fn() });
  const actions = document.createElement('div');
  document.body.append(actions);
  try {
    await act(async () =>
      root.render(
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={actions}
          config={defaultConfig}
          warps={[]}
          threads={[]}
          reveal={vi.fn()}
          thread={thread}
          openPalette={vi.fn()}
          fail={vi.fn()}
          select={vi.fn()}
          dates={{ from: '', to: '' }}
          setDates={vi.fn()}
        />,
      ),
    );
    await act(async () =>
      actions.querySelector<HTMLButtonElement>('[aria-label="Workspace menu"]')!.click(),
    );
    await act(async () => button('Change workspace…').click());
    expect(document.querySelector('[role="dialog"]')).not.toBeNull();
    expect(input('Workspace').value).toBe(thread.cwd);
    expect(open).not.toHaveBeenCalled();
    expect(workflow).not.toHaveBeenCalled();
  } finally {
    actions.remove();
  }
});

it("renames and retires from the workspace menu through the window's own save", async () => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: vi.fn() });
  const actions = document.createElement('div');
  document.body.append(actions);
  const save = vi.fn(() => Promise.resolve());
  try {
    await act(async () =>
      root.render(
        <RecordPane
          actionsTarget={actions}
          config={defaultConfig}
          warps={[]}
          threads={[]}
          reveal={vi.fn()}
          thread={thread}
          openPalette={vi.fn()}
          fail={vi.fn()}
          select={vi.fn()}
          dates={{ from: '', to: '' }}
          setDates={vi.fn()}
          save={save}
          finish={vi.fn()}
        />,
      ),
    );
    const menu = () =>
      actions.querySelector<HTMLButtonElement>('[aria-label="Workspace menu"]')!.click();
    await act(async () => menu());
    await act(async () => {
      const name = document.querySelector<HTMLInputElement>('.workspace-menu-name input')!;
      name.value = 'Renamed here';
      name.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    });
    expect(save).toHaveBeenCalledWith({ id: thread.id, title: 'Renamed here' });
    await act(async () => button('Retire').click());
    // The menu closes on the click, so a confirmation of the move points at its ··· button.
    expect(save).toHaveBeenCalledWith(
      { id: thread.id, placement: 'retired' },
      actions.querySelector('[aria-label="Workspace menu"]'),
    );
  } finally {
    actions.remove();
  }
});

it('shows pending feedback, rejects duplicate submits, and retains failed input for retry', async () => {
  const binding = deferred<unknown>();
  vi.mocked(workflow).mockReturnValueOnce(binding.promise);
  await render();
  await type('Workspace', '/work/project');
  await submit();
  expect(button('Change workspace').disabled).toBe(true);
  expect(input('Workspace').disabled).toBe(true);
  expect(document.body.textContent).toContain('Changing workspace…');
  await submit();
  await act(async () => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })));
  expect(workflow).toHaveBeenCalledOnce();
  expect(close).not.toHaveBeenCalled();
  await act(async () => binding.reject(new Error('Could not save workspace change')));
  expect(document.querySelector('[role="alert"]')?.textContent).toContain(
    'Could not save workspace change',
  );
  expect(input('Workspace').value).toBe('/work/project');
  expect(button('Change workspace').disabled).toBe(false);
  await submit();
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(close).toHaveBeenCalledOnce();
});

it('keeps rejected background setup requests retryable without a separate connection request', async () => {
  await render();
  await type('Workspace', '/work/retry');
  vi.mocked(workflow).mockRejectedValueOnce(new Error('Thread became busy'));
  await submit();
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('Thread became busy');
  expect(button('Change workspace').disabled).toBe(false);
  expect(close).not.toHaveBeenCalled();
  await submit();
  expect(workflow).toHaveBeenLastCalledWith(thread.id, 'bind', { cwd: '/work/retry' });
  expect(close).toHaveBeenCalledOnce();
});

it('does not dismiss a new dialog when an earlier thread finishes binding', async () => {
  const binding = deferred<unknown>();
  vi.mocked(workflow).mockReturnValueOnce(binding.promise);
  await render();
  await submit();
  await render({ ...thread, id: 'other-thread' });
  await act(async () => binding.resolve(undefined));
  expect(close).not.toHaveBeenCalled();
  expect(button('Change workspace').disabled).toBe(false);
});

it('keeps the local picker pending, preserves cancellation, and reports picker errors', async () => {
  const chosen = deferred<string | null>();
  vi.mocked(open).mockReturnValueOnce(chosen.promise);
  await render();
  await act(async () => button('Browse').click());
  expect(input('Workspace').disabled).toBe(true);
  expect(button('Change workspace').disabled).toBe(true);
  await submit();
  expect(workflow).not.toHaveBeenCalled();
  await act(async () => chosen.resolve(null));
  expect(input('Workspace').value).toBe(thread.cwd);
  vi.mocked(open).mockRejectedValueOnce(new Error('Picker failed'));
  await act(async () => button('Browse').click());
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('Picker failed');
  expect(button('Browse').disabled).toBe(false);
});

it.each<Partial<Thread>>([
  { status: 'running' },
  { status: 'waiting' },
  { status: 'delegating' },
  { compacting: true },
  { runningTools: ['tool-call'] },
  { setup: { state: 'preparing', detail: 'Creating worktree' } },
])('prevents binding a busy thread: %j', async (busy) => {
  await render({ ...thread, ...busy });
  expect(button('Change workspace').disabled).toBe(true);
  await submit();
  expect(workflow).not.toHaveBeenCalled();
});

it('keeps background failure visible with retry and dismiss actions for the same thread', async () => {
  await act(async () =>
    root.render(
      <StatusBar
        threads={[]}
        thread={{
          ...thread,
          setup: { state: 'failed', detail: 'Remote connection lost' },
        }}
        attach={{ state: 'local' }}
        refreshAll={vi.fn()}
        openHosts={vi.fn()}
        config={defaultConfig}
        home="/home"
        fail={vi.fn()}
        openEndpoints={vi.fn()}
      />,
    ),
  );
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Remote connection lost',
  );
  expect(container.textContent).toContain(thread.cwd);
  await act(async () => button('Retry').click());
  expect(workflow).toHaveBeenLastCalledWith(thread.id, 'retry_setup');
  await act(async () => button('Dismiss').click());
  expect(workflow).toHaveBeenLastCalledWith(thread.id, 'dismiss_setup');
});

it('allows replacing a failed setup with another workspace', async () => {
  await render({
    ...thread,
    setup: { state: 'failed', detail: 'Host unavailable' },
  });
  expect(button('Change workspace').disabled).toBe(false);
  await type('Workspace', '/local/recovery');
  await submit();
  expect(workflow).toHaveBeenCalledExactlyOnceWith(thread.id, 'bind', { cwd: '/local/recovery' });
  expect(close).toHaveBeenCalledOnce();
});

it('requires a local path and dismisses without binding', async () => {
  await render();
  await type('Workspace', '');
  expect(button('Change workspace').disabled).toBe(true);
  await submit();
  await act(async () => button('Cancel').click());
  expect(close).toHaveBeenCalledOnce();
  expect(workflow).not.toHaveBeenCalled();
});

it('shows the Daily view and a saved Daily tab only while Daily is on', async () => {
  const saved = JSON.stringify({
    tabs: [{ id: 'daily', kind: 'daily' }],
    active: 'daily',
    document: '',
  });
  vi.stubGlobal('localStorage', { getItem: () => saved, setItem: vi.fn() });
  const render = (daily: boolean) =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={{ ...defaultConfig, daily }}
        warps={[]}
        threads={[]}
        reveal={vi.fn()}
        thread={thread}
        openPalette={vi.fn()}
        fail={vi.fn()}
        select={vi.fn()}
        dates={{ from: '', to: '' }}
        setDates={vi.fn()}
      />,
    );
  await act(async () => render(false));
  expect(container.querySelector('[aria-label="Daily"]')).toBeNull();
  expect(container.querySelector('[data-tab] [role="tab"]')).toBeNull();
  await act(async () => render(true));
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Views"]')!.click());
  expect(
    [...document.querySelectorAll('[role="menuitem"]')].some((item) =>
      item.textContent?.startsWith('Daily'),
    ),
  ).toBe(true);
  expect(container.querySelector('[role="tab"]')?.textContent).toContain('Daily');
});

it('drops a saved tab whose view no longer exists and keeps the others', async () => {
  const saved = JSON.stringify({
    tabs: [
      { id: 'board', kind: 'board' },
      {
        id: 'file:/repo/notes.md',
        kind: 'external',
        path: 'notes.md',
        cwd: '/repo',
        host: null,
        reason: 'binary',
      },
      {
        id: 'file:/repo/old.md',
        kind: 'external',
        path: 'old.md',
        cwd: '/repo',
        reason: 'binary',
      },
    ],
    active: 'board',
    document: '',
  });
  vi.stubGlobal('localStorage', { getItem: () => saved, setItem: vi.fn() });
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={null}
        config={defaultConfig}
        warps={[]}
        threads={[]}
        reveal={vi.fn()}
        thread={thread}
        openPalette={vi.fn()}
        fail={vi.fn()}
        select={vi.fn()}
        dates={{ from: '', to: '' }}
        setDates={vi.fn()}
      />,
    ),
  );
  const tabs = [...container.querySelectorAll('[role="tab"]')].map((tab) => tab.textContent);
  expect(tabs, 'a tab from before hosts names no machine and is dropped').toHaveLength(1);
  expect(tabs[0]).toContain('notes.md');
});
