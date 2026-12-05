// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { defaultConfig, type Artifact, type Thread } from '../src/types';
import type { WorkspaceState } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return { workflow: vi.fn(), act: vi.fn(), saveThread: vi.fn(), isLinkError, LinkError };
});
vi.mock('../src/PlanEditor', () => ({ default: () => <div className="plan-editor-stub" /> }));
// The pane's modules load once, with the file: a second of loading inside
// the first test's hook is what timed out on a loaded machine. Each test
// still imports them afresh after resetting modules.
await import('../src/RecordPane');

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
const plan: Artifact = {
  id: 'p1',
  threadId: 'owner',
  kind: 'plan',
  title: 'Ship the fix',
  summary: '',
  text: '# Ship the fix',
  revision: 1,
  at: '2026-11-02T23:00:00Z',
};
const never = new Promise(() => {});
let workflow: typeof import('../src/api').workflow;
let RecordPane: typeof import('../src/RecordPane').RecordPane;
let container: HTMLDivElement;
let root: Root;

async function render() {
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={null}
        visible
        config={defaultConfig}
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

const panel = () => container.querySelector<HTMLElement>('#panel-plan\\:p1')!;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom has none; the plan preview's quote button follows layout with one.
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.resetModules();
  ({ workflow } = await import('../src/api'));
  ({ RecordPane } = await import('../src/RecordPane'));
  localStorage.clear();
  const workspace: WorkspaceState = {
    tabs: [{ id: 'plan:p1', kind: 'plan', artifactId: 'p1', threadId: 'owner' }],
    active: 'plan:p1',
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
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('paints a plan tab without waiting for the plans index', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread, operation) =>
    operation === 'plan' ? plan : never,
  );
  await render();
  expect(panel().querySelector('.plan-pane')).not.toBeNull();
  expect(container.querySelector('#tab-plan\\:p1')?.textContent).toBe('Ship the fix');
  expect(vi.mocked(workflow).mock.calls.map(([, operation]) => operation)).not.toContain('plans');
});

it('shows a failed plan load in the padded pane body with a working Retry', async () => {
  vi.mocked(workflow).mockRejectedValueOnce(new Error('database is locked'));
  vi.mocked(workflow).mockResolvedValueOnce(null);
  await render();
  const failure = panel().querySelector<HTMLElement>('.document-body[role="alert"]')!;
  expect(failure.textContent).toContain('database is locked');
  await act(async () => failure.querySelector('button')!.click());
  expect(panel().querySelector('.document-body[role="status"]')?.textContent).toContain(
    'Plan not found',
  );
});
