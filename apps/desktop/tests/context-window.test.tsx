// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend, workflow } from '../src/api';
import { ContextWindowMenu } from '../src/ContextWindowMenu';
import { setHostsForTest } from '../src/hosts';
import { DaemonCapabilities } from '../src/hooks';
import { NewThread, runThreadWorkflow } from '../src/NewThread';
import { defaultConfig, type Config, type Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), workflow: vi.fn(), backend: vi.fn() }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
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
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [] });
  vi.mocked(workflow).mockImplementation(async (id, operation, input) => {
    if (operation === 'projects') return [project];
    if (operation === 'worktrees')
      return [{ path: '/repo', branch: 'main', head: null, primary: true, owner: null }];
    if (operation === 'import_candidates') return [];
    if (operation === 'worktree_defaults') return { branch: 'new', destination: '/new' };
    if (operation === 'create') {
      const remote = input && 'host' in input && input.host;
      return { ...input, id, host: remote ? 'vm-host' : 'mac-host' };
    }
    throw new Error(`Unexpected operation: ${operation}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  setHostsForTest({});
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function renderNewThread(model = 'gpt-5.5', config = defaultConfig, initialHost?: string) {
  await act(async () =>
    root.render(
      <NewThread
        config={config}
        initialHost={initialHost}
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

it.each(['new', 'menu'])(
  'loads the serving catalog before offering fallback tiers in %s',
  async (surface) => {
    const model = 'openrouter/vendor/model:free';
    const config: Config = {
      ...defaultConfig,
      providers: [
        {
          id: 'openrouter',
          api: 'chat',
          baseUrl: `https://${surface}.example`,
          credential: 'none',
        },
      ],
    };
    let resolve!: (list: unknown) => void;
    vi.mocked(backend).mockReturnValueOnce(
      new Promise((done) => {
        resolve = done;
      }),
    );
    if (surface === 'new') await renderNewThread(model, config);
    else {
      const thread = { model, contextWindow: null, window: 0 } as Thread;
      await act(async () =>
        root.render(<ContextWindowMenu config={config} thread={thread} choose={vi.fn()} />),
      );
      await act(async () =>
        container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!.click(),
      );
    }
    expect(backend).toHaveBeenCalledWith('models', expect.anything());
    expect(container.textContent).not.toContain('1M');
    await act(async () =>
      resolve({ models: [{ id: model, defaultContextWindow: 32_768 }], errors: [] }),
    );
    expect(container.textContent).not.toContain('1M');
    if (surface === 'menu') expect(container.textContent).toContain('33K');
    else expect(container.querySelector('[aria-label="Context window"]')).toBeNull();
  },
);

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

/**
 * This computer has a ChatGPT provider alone; the linked host vm-ada, whose
 * model list this window has not loaded, runs Gemini.
 */
const mac: Config = {
  ...defaultConfig,
  providers: [
    { id: 'chatgpt', api: 'responses', baseUrl: 'https://chatgpt.example', credential: 'none' },
  ],
};

function linkHost() {
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'model_route'
      ? { provider: 'gemini', model: 'gemini-4-carbon' }
      : { models: [], errors: [] },
  );
  setHostsForTest({
    self: { id: 'mac-host', name: 'the Mac' },
    config: { defaultHost: '', hosts: [{ name: 'vm-ada', workspace: '', command: [] }] },
    hosts: [{ id: 'vm-host', name: 'vm-ada', state: 'connected' }],
  });
}

it.each([
  // On the linked host, as its daemon reads the reference: Gemini's tiers, 1M first.
  ['vm-host', 'gemini/gemini-4-carbon', '1M', ['Model default (1M)', '200K'], 200_000],
  // Here, by this computer's own provider.
  ['mac-host', 'chatgpt/gpt-6.2-astra', '272K', ['Model default (272K)', '1M'], 1_000_000],
] as const)(
  'offers the thread menu the tiers of the host that runs it (%s)',
  async (host, model, label, labels, other) => {
    linkHost();
    const choose = vi.fn();
    const thread = { model, contextWindow: null, window: 0, host } as Thread;
    await act(async () =>
      root.render(<ContextWindowMenu config={mac} thread={thread} choose={choose} />),
    );
    const trigger = container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!;
    expect(trigger.textContent).toContain(label);
    await act(async () => trigger.click());
    const options = [...container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')];
    expect(options.map((option) => option.textContent)).toEqual(labels);
    expect(options[0].getAttribute('aria-checked')).toBe('true');
    // The default stays no choice, so the host keeps its own default.
    await act(async () => options[0].click());
    expect(choose).toHaveBeenLastCalledWith(null);
    await act(async () => options[1].click());
    expect(choose).toHaveBeenLastCalledWith(other);
  },
);

it('keeps legacy context choices when a linked host cannot list its models', async () => {
  linkHost();
  const thread = {
    model: 'work/unlisted',
    host: 'vm-host',
    contextWindow: null,
    window: 0,
  } as Thread;
  const choose = vi.fn();
  await act(async () =>
    root.render(
      <DaemonCapabilities.Provider value={['model_availability']}>
        <ContextWindowMenu config={mac} thread={thread} choose={choose} />
      </DaemonCapabilities.Provider>,
    ),
  );
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!.click(),
  );
  await act(async () =>
    container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')[1].click(),
  );
  expect(choose).toHaveBeenCalledWith(1_000_000);
  expect(backend).not.toHaveBeenCalled();
});

it.each([
  ['gpt-5.5', false],
  ['gpt-5.5', undefined],
  ['claude-opus-5-5', undefined],
] as const)(
  'leaves automatic defaults to a linked host (%s, explicit: %s)',
  async (model, explicit) => {
    linkHost();
    await renderNewThread(
      model,
      { ...mac, defaultModel: model, defaultModelExplicit: explicit },
      'vm-ada',
    );
    await select('Workspace', '/repo');
    await act(async () => {
      container
        .querySelector('form')!
        .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    const input = vi.mocked(workflow).mock.calls.find((call) => call[1] === 'create')![2];
    expect(input).toMatchObject({ host: 'vm-ada', contextWindow: null });
    expect(input).not.toHaveProperty('model');
    expect(input).not.toHaveProperty('effort');
    expect(container.querySelector('[aria-label="Context window"]')).toBeNull();
  },
);

it('keeps an exact bare ID from an older local daemon on a linked host', async () => {
  linkHost();
  await renderNewThread('custom-model', { ...mac, defaultModel: 'custom-model' }, 'vm-ada');
  await select('Workspace', '/repo');
  await act(async () => {
    container
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(workflow).toHaveBeenCalledWith(
    expect.anything(),
    'create',
    expect.objectContaining({ model: 'custom-model', effort: 'high' }),
  );
});

it('accepts an unlisted custom model when the older owner confirms its route', async () => {
  linkHost();
  const model = 'custom/vendor/large';
  const config = { ...mac, providers: [{ ...mac.providers[0], id: 'custom' }] };
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'models'
      ? { models: [], errors: [] }
      : { provider: 'custom', model: 'vendor/large' },
  );
  const thread = { id: 'unlisted', host: 'vm-host', model };
  vi.mocked(workflow).mockResolvedValue(thread);
  await expect(
    runThreadWorkflow(thread.id, 'create', config, { host: 'vm-ada', model }),
  ).resolves.toMatchObject(thread);
});

it.each(['import', 'create'] as const)(
  'checks the legacy %s reply even after an exact listing',
  async (operation) => {
    linkHost();
    const model = 'chatgpt/shared';
    vi.mocked(backend).mockResolvedValue({ models: [{ id: model }], errors: [] });
    vi.mocked(workflow).mockResolvedValue({ id: 't', model: 'other/chatgpt/shared' });
    await expect(runThreadWorkflow('t', operation, mac, { host: 'vm-ada', model })).rejects.toThrow(
      model,
    );
  },
);

it('rechecks the owner’s route when import kept the reference but lost the provider', async () => {
  linkHost();
  const model = 'chatgpt/shared';
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'models' ? { models: [{ id: model }], errors: [] } : { provider: 'other', model },
  );
  vi.mocked(workflow).mockResolvedValue({ id: 't', host: 'vm-host', model });
  await expect(runThreadWorkflow('t', 'import', mac, { host: 'vm-ada', model })).rejects.toThrow(
    model,
  );
  expect(backend).toHaveBeenCalledWith('model_route', { host: 'vm-host', model });
});

it.each(['models', 'model_route'])(
  'gives connection guidance when the older owner cannot answer %s',
  async (failed) => {
    linkHost();
    vi.mocked(backend).mockImplementation(async (method) => {
      if (method === failed) throw new Error('Unsupported request');
      return { models: [], errors: [] };
    });
    await expect(
      runThreadWorkflow('offline', 'create', mac, { host: 'vm-ada', model: 'chatgpt/shared' }),
    ).rejects.toThrow(/vm-ada.*connection.*update River Pilot/);
    expect(workflow).not.toHaveBeenCalled();
  },
);

it('refuses a different account with the same model on an older linked host', async () => {
  linkHost();
  const model = 'chatgpt/gpt-5.5';
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'model_route'
      ? { provider: 'another', model: 'gpt-5.5' }
      : { models: [{ id: 'another/gpt-5.5' }], errors: [] },
  );
  await renderNewThread(
    model,
    { ...mac, defaultModel: model, defaultModelExplicit: true },
    'vm-ada',
  );
  await select('Workspace', '/repo');
  await act(async () => {
    container
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(container.textContent).toContain(model);
  expect(container.textContent).toMatch(/chosen model.*Settings/);
  expect(vi.mocked(workflow).mock.calls.some((call) => call[1] === 'create')).toBe(false);
});

it('offers a new thread on a linked host that host’s tiers and creates it on its default', async () => {
  linkHost();
  await renderNewThread('gemini/gemini-4-carbon', mac, 'vm-ada');
  const picker = container.querySelector<HTMLSelectElement>('[aria-label="Context window"]')!;
  expect([...picker.options].map((option) => [option.value, option.textContent])).toEqual([
    ['', 'Model default (1M)'],
    ['200000', '200K'],
  ]);
  await select('Workspace', '/repo');
  await act(async () => {
    container
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  const call = vi.mocked(workflow).mock.calls.find((call) => call[1] === 'create')!;
  expect(call[2]).toMatchObject({
    host: 'vm-ada',
    model: 'gemini/gemini-4-carbon',
    contextWindow: null,
  });
});

it('drops a new thread’s tier when another host makes it the default, and keeps it dropped', async () => {
  linkHost();
  await renderNewThread('gemini/gemini-4-carbon', mac, 'vm-ada');
  const picker = () => container.querySelector<HTMLSelectElement>('[aria-label="Context window"]')!;
  const hostChoice = (label: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(
      (choice) => choice.textContent === label,
    )!;
  await select('Context window', '200000');
  expect(picker().value).toBe('200000');
  // Here, without a Gemini provider, 200K is the model's default: no choice.
  await act(async () => hostChoice('the Mac').click());
  expect([...picker().options].map((option) => option.textContent)).toEqual([
    'Model default (200K)',
    '1M',
  ]);
  expect(picker().value).toBe('');
  expect(picker().selectedIndex).toBe(0);
  // Back on vm-ada, the dropped choice does not return.
  await act(async () => hostChoice('vm-ada').click());
  expect(picker().value).toBe('');
  await select('Workspace', '/repo');
  await act(async () => {
    container
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  const call = vi.mocked(workflow).mock.calls.find((call) => call[1] === 'create')!;
  expect(call[2]).toMatchObject({ host: 'vm-ada', contextWindow: null });
});
