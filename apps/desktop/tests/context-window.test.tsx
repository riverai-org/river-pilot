// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { ContextWindowMenu } from '../src/ContextWindowMenu';
import { NewThread } from '../src/NewThread';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), workflow: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
const project = { root: '/repo', name: 'repo' };
const created = vi.fn();
const close = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', {
    getItem: vi.fn(() => null),
    setItem: vi.fn(),
    removeItem: vi.fn(),
  });
  vi.mocked(workflow).mockImplementation(async (id, operation) => {
    if (operation === 'projects') return [project];
    if (operation === 'worktrees')
      return [{ path: '/repo', branch: 'main', head: null, primary: true, owner: null }];
    if (operation === 'import_candidates') return [];
    if (operation === 'worktree_defaults') return { branch: 'new', destination: '/new' };
    if (operation === 'create') return { id };
    throw new Error(`Unexpected operation: ${operation}`);
  });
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

async function renderNewThread(model = 'gpt-5.5') {
  await act(async () =>
    root.render(
      <NewThread
        config={defaultConfig}
        model={model}
        effort="high"
        threads={[]}
        warps={[]}
        project={project}
        defaultWorkspace="/repo"
        created={created}
        close={close}
      />,
    ),
  );
}

async function select(label: string, value: string) {
  await act(async () => {
    const select = container.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`)!;
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  });
}

it.each([null, 1_000_000])(
  'creates with canonical contextWindow=%s without changing the model',
  async (contextWindow) => {
    await renderNewThread();
    const picker = container.querySelector<HTMLSelectElement>('[aria-label="Context window"]')!;
    expect([...picker.options].map((option) => option.value)).toEqual(['', '1000000']);
    if (contextWindow !== null) await select('Context window', String(contextWindow));
    await select('Workspace', '/repo');
    await act(async () => {
      container
        .querySelector('form')!
        .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    const call = vi.mocked(workflow).mock.calls.find((call) => call[1] === 'create')!;
    expect(call[2]).toMatchObject({ model: 'gpt-5.5', effort: 'high', contextWindow });
    expect(call[2]).not.toHaveProperty('window');
    expect(created).toHaveBeenCalledOnce();
  },
);

it('hides the new-thread picker for one tier and resets an unsupported selection on model change', async () => {
  await renderNewThread();
  await select('Context window', '1000000');
  await renderNewThread('gemini-4-argon');
  expect(container.querySelector('[aria-label="Context window"]')).toBeNull();
  await renderNewThread();
  expect(container.querySelector<HTMLSelectElement>('[aria-label="Context window"]')!.value).toBe(
    '',
  );
});

it('offers the thread menu tiers, shows canonical over legacy selection, and resets to default', async () => {
  const choose = vi.fn();
  const thread = { model: 'gpt-5.5', contextWindow: 1_000_000, window: 400_000 } as Thread;
  await act(async () =>
    root.render(<ContextWindowMenu config={defaultConfig} thread={thread} choose={choose} />),
  );
  const trigger = container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!;
  expect(trigger.textContent).toContain('1M');
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  await act(async () => trigger.click());
  const options = [...container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')];
  expect(options.map((option) => option.getAttribute('aria-checked'))).toEqual(['false', 'true']);
  await act(async () => options[0].click());
  expect(choose).toHaveBeenLastCalledWith(null);
  await act(async () => options[1].click());
  expect(choose).toHaveBeenLastCalledWith(1_000_000);
});
