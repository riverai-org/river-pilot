// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { Palette } from '../src/Palette';
import { useLoadedModels } from '../src/model-catalog';
import { report } from '../src/report';
import { defaultConfig, type Config, type ModelList, type ProviderConfig } from '../src/types';

const native = vi.hoisted(() => ({
  /** Whether each account's sign-in is ready, as `sign_in_status` and `chatgpt_status` say. */
  ready: new Map<string, boolean>(),
  /** Why the status call fails, while set. */
  statusFails: '',
  expired: false,
  pending: false,
  handlers: new Map<string, Set<(event: { payload: unknown }) => void>>(),
  calls: [] as string[],
}));

vi.mock('../src/api', () => ({ backend: vi.fn() }));
vi.mock('../src/report', () => ({ report: vi.fn(async () => {}) }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: { account?: string }) => {
    const account = command === 'chatgpt_status' ? 'chatgpt' : args?.account;
    native.calls.push(`${command} ${account}`);
    if (command === 'sign_in_begin' || command === 'chatgpt_begin') {
      native.pending = true;
      return;
    }
    if (command !== 'sign_in_status' && command !== 'chatgpt_status')
      throw new Error(`unexpected command ${command}`);
    if (native.statusFails) throw new Error(native.statusFails);
    return {
      signedIn: native.expired || native.ready.get(account ?? '') === true,
      requiresReauth: native.expired,
      pending: native.pending,
      ready: native.ready.get(account ?? '') ?? false,
    };
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    const handlers = native.handlers.get(event) ?? new Set<typeof handler>();
    native.handlers.set(event, handlers);
    handlers.add(handler);
    return () => {
      handlers.delete(handler);
      if (!handlers.size) native.handlers.delete(event);
    };
  }),
}));

let sequence = 0;
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let config: Config;

/** A sign-in's providers, one per wire API, read as one group. */
function signInProviders(account: string, name: string): ProviderConfig[] {
  return ['', '-messages'].map((suffix) => ({
    id: `${account}${suffix}`,
    name,
    api: suffix ? 'messages' : 'responses',
    baseUrl: `https://${account}-${sequence}.test/v1`,
    auth: 'bearer',
    credential: `session:${account}`,
  }));
}

function waiting(account: string, name: string): ModelList['unavailable'] {
  return ['', '-messages'].map((suffix) => ({
    provider: `${account}${suffix}`,
    providerName: name,
    group: account,
    groupName: name,
    reason: `Sign in to ${name} in Settings to use this provider`,
  }));
}

const signedOut: ModelList = { models: [], errors: [], unavailable: waiting('hosted', 'Hosted') };
const signedIn: ModelList = {
  models: [
    {
      id: 'hosted/model-a',
      model: 'model-a',
      provider: 'hosted',
      endpoint: 'hosted',
      group: 'hosted',
      groupName: 'Hosted',
      api: 'responses',
    },
    {
      id: 'hosted-messages/model-b',
      model: 'model-b',
      provider: 'hosted-messages',
      endpoint: 'hosted-messages',
      group: 'hosted',
      groupName: 'Hosted',
      api: 'messages',
    },
  ],
  errors: [],
  unavailable: [],
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  sequence++;
  config = { ...defaultConfig, providers: signInProviders('hosted', 'Hosted') };
  native.ready.clear();
  native.pending = native.expired = false;
  native.statusFails = '';
  native.calls.length = 0;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.mocked(backend).mockReset();
  vi.mocked(report).mockClear();
  vi.unstubAllGlobals();
});

async function open() {
  await act(async () => {
    root.render(
      <Palette
        config={config}
        current=""
        currentEffort="high"
        currentWindow={0}
        recent={[]}
        choose={vi.fn()}
        close={vi.fn()}
      />,
    );
  });
}

/** The host says `account`'s sign-in changed, as `river-pilot-sign-in` does. */
async function signInChanged(event: string, payload: unknown) {
  const handlers = native.handlers.get(event);
  expect(handlers, `listening for ${event}`).toBeDefined();
  await act(async () => {
    for (const handler of handlers!) handler({ payload });
  });
}

const options = () =>
  [...container.querySelectorAll('[role="option"] strong')].map((option) => option.textContent);
const notes = () => container.querySelector('.palette-errors')?.textContent ?? '';
const empty = () => container.querySelector('#model-options .empty')?.textContent;

it('lists a provider as soon as its sign-in completes, saying it loads meanwhile', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  expect(notes()).toBe('Hosted: Sign in');
  expect(empty()).toBe('No model matches.');

  // The sign-in completes well inside the thirty seconds a waiting provider
  // would otherwise wait for its next listing.
  native.ready.set('hosted', true);
  const listing = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(listing.promise);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(backend).toHaveBeenCalledTimes(2);
  expect(native.calls).toEqual(Array(3).fill('sign_in_status hosted'));
  expect(notes()).toBe('Hosted: Loading models…');
  expect(notes()).not.toContain('Sign in');
  expect(empty()).toBe('Loading models…');

  await act(async () => listing.resolve(signedIn));
  expect(options()).toEqual(['model-a', 'model-b']);
  expect(notes()).toBe('');
});

it('renews an expired account once for its whole group without leaving the picker', async () => {
  native.expired = true;
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  const buttons = container.querySelectorAll<HTMLButtonElement>('.palette-errors button');
  expect(buttons).toHaveLength(1);
  expect(buttons[0].textContent).toBe('Sign in again');
  expect(notes()).not.toContain('Settings');
  await act(async () => buttons[0].click());
  expect(native.calls.filter((call) => call.startsWith('sign_in_begin'))).toEqual([
    'sign_in_begin hosted',
  ]);
  expect(notes()).toContain('Finish signing in in your browser');
  native.pending = native.expired = false;
  native.ready.set('hosted', true);
  vi.mocked(backend).mockResolvedValueOnce(signedIn);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(options()).toEqual(['model-a', 'model-b']);
  expect(notes()).toBe('');
});

it('does not start local sign-in for a linked host with the same provider', async () => {
  await openWith(signedOut, { host: 'remote', close: vi.fn() });
  expect(container.querySelector('.palette-errors button')).toBeNull();
  expect(notes()).toContain('Hosted');
});

it('lists again when ChatGPT signs in', async () => {
  config = { ...defaultConfig, providers: signInProviders('chatgpt', 'ChatGPT') };
  vi.mocked(backend).mockResolvedValueOnce({
    models: [],
    errors: [],
    unavailable: waiting('chatgpt', 'ChatGPT'),
  });
  await open();
  native.ready.set('chatgpt', true);
  const listing = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(listing.promise);
  await signInChanged('river-pilot-chatgpt', null);
  expect(native.calls).toEqual(Array(3).fill('chatgpt_status chatgpt'));
  expect(backend).toHaveBeenCalledTimes(2);
  expect(notes()).toBe('ChatGPT: Loading models…');
  await act(async () =>
    listing.resolve({
      models: [{ id: 'chatgpt/gpt-5.5', model: 'gpt-5.5', provider: 'chatgpt', api: 'responses' }],
      errors: [],
      unavailable: [],
    }),
  );
  expect(options()).toEqual(['GPT-5.5']);
});

it('lists again without claiming models load while a sign-in has only started', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  const listing = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(listing.promise);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(backend).toHaveBeenCalledTimes(2);
  expect(notes()).toBe('Hosted: Sign in');
  await act(async () => listing.resolve(signedOut));
  expect(notes()).toBe('Hosted: Sign in');
});

it('marks only the providers of the account that signed in', async () => {
  config = {
    ...defaultConfig,
    providers: [...signInProviders('hosted', 'Hosted'), ...signInProviders('other', 'Other')],
  };
  vi.mocked(backend).mockResolvedValueOnce({
    models: [],
    errors: [],
    unavailable: [...waiting('hosted', 'Hosted')!, ...waiting('other', 'Other')!],
  });
  await open();
  native.ready.set('hosted', true);
  const listing = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(listing.promise);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(notes()).toContain('Hosted: Loading models…');
  expect(notes()).toContain('Other: Sign in');
  await act(async () => listing.resolve({ ...signedIn, unavailable: waiting('other', 'Other') }));
  expect(options()).toEqual(['model-a', 'model-b']);
  expect(notes()).toBe('Other: Sign in');
});

it('asks again after a listing that started before the sign-in completed', async () => {
  const before = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(before.promise);
  await open();
  expect(backend).toHaveBeenCalledTimes(1);
  native.ready.set('hosted', true);
  const after = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(after.promise);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  // The listing under way may have read the account signed out.
  await act(async () => before.resolve(signedOut));
  expect(backend).toHaveBeenCalledTimes(2);
  expect(notes()).toBe('Hosted: Loading models…');
  await act(async () => after.resolve(signedIn));
  expect(options()).toEqual(['model-a', 'model-b']);
});

it('leaves a list nothing shows until its next look, which asks at once', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  await act(async () => root.render(null));
  native.ready.set('hosted', true);
  // Something else still listens, as the composer's model name does.
  const other = createRoot(document.createElement('div'));
  function Reader() {
    useLoadedModels({ ...config, providers: signInProviders('elsewhere', 'Elsewhere') });
    return null;
  }
  await act(async () => other.render(<Reader />));
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(backend).toHaveBeenCalledTimes(1);
  vi.mocked(backend).mockResolvedValueOnce(signedIn);
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  expect(options()).toEqual(['model-a', 'model-b']);
  await act(async () => other.unmount());
});

it('stops listening for sign-ins once nothing shows a model list', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  expect(native.handlers.has('river-pilot-sign-in')).toBe(true);
  expect(native.handlers.has('river-pilot-chatgpt')).toBe(true);
  await act(async () => root.render(null));
  await act(async () => undefined);
  expect(native.handlers.size).toBe(0);
});

it('asks again at the next look when a listing nothing showed answers after the sign-in', async () => {
  const before = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(before.promise);
  await open();
  await act(async () => root.render(null));
  // Something else keeps the watcher up, as the composer's model name does.
  const other = createRoot(document.createElement('div'));
  function Reader() {
    useLoadedModels({ ...config, providers: signInProviders('elsewhere', 'Elsewhere') });
    return null;
  }
  await act(async () => other.render(<Reader />));
  native.ready.set('hosted', true);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  // The listing asked before the sign-in answers afterwards.
  await act(async () => before.resolve(signedOut));
  vi.mocked(backend).mockResolvedValueOnce(signedIn);
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  expect(options()).toEqual(['model-a', 'model-b']);
  await act(async () => other.unmount());
});

it('lists again after a sign-in when the first listing failed', async () => {
  vi.mocked(backend).mockRejectedValueOnce(new Error('host away'));
  await open();
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('host away');
  native.ready.set('hosted', true);
  vi.mocked(backend).mockResolvedValueOnce(signedIn);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(backend).toHaveBeenCalledTimes(2);
  expect(options()).toEqual(['model-a', 'model-b']);
  expect(container.querySelector('[role="alert"]')).toBeNull();
});

it('keeps saying a provider loads until the last listing its sign-ins asked for answers', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  native.ready.set('hosted', true);
  const first = deferred<ModelList>();
  const second = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(backend).toHaveBeenCalledTimes(2);
  // The first fails; the second, asked after the later change, still runs.
  await act(async () => first.reject(new Error('blip')));
  expect(backend).toHaveBeenCalledTimes(3);
  expect(notes()).toContain('Hosted: Loading models…');
  expect(notes()).not.toContain('Sign in');
  await act(async () => second.resolve(signedIn));
  expect(options()).toEqual(['model-a', 'model-b']);
  expect(notes()).not.toContain('Loading');
});

it('reports a status it could not read and lists again all the same', async () => {
  vi.mocked(backend).mockResolvedValueOnce(signedOut);
  await open();
  native.statusFails = 'status unreadable';
  vi.mocked(backend).mockResolvedValueOnce(signedIn);
  await signInChanged('river-pilot-sign-in', { account: 'hosted' });
  expect(report).toHaveBeenCalledWith(new Error('status unreadable'));
  expect(backend).toHaveBeenCalledTimes(2);
  expect(options()).toEqual(['model-a', 'model-b']);
});

it('joins the thread’s own model to its provider with a dot in the row, not a style', async () => {
  native.ready.set('hosted', true);
  vi.mocked(backend).mockResolvedValue(signedIn);
  await act(async () => {
    root.render(
      <Palette
        config={config}
        current="hosted/model-a"
        currentEffort="high"
        currentWindow={0}
        recent={['hosted/model-a']}
        choose={vi.fn()}
        close={vi.fn()}
      />,
    );
  });
  const rows = [...container.querySelectorAll('[role="option"]')];
  // The recent row names its provider beside it, and the dot joins them.
  const recent = rows[0];
  expect(
    [...recent.children].map((child) => child.className || child.tagName.toLowerCase()),
  ).toEqual(['strong', 'model-dot', 'small', 'model-favorite']);
  expect(recent.querySelector('small')?.textContent).toBe('Hosted');
  // Under its group's heading, nothing stands beside it to join.
  expect(container.querySelectorAll('.model-dot')).toHaveLength(1);
});

async function openWith(
  list: ModelList,
  more: {
    openProviders?(): void;
    addProvider?(): void;
    close(): void;
    choose?: Parameters<typeof Palette>[0]['choose'];
    host?: string;
    hostName?: string;
    recent?: string[];
    anchor?: DOMRect;
  },
  /** What the daemon says of the thread's own model (`model_availability`). */
  available: boolean | null = false,
) {
  native.ready.set('hosted', !list.unavailable?.length);
  vi.mocked(backend).mockImplementation((method: string) =>
    Promise.resolve(method === 'model_availability' ? { available } : list),
  );
  await act(async () => {
    root.render(
      <DaemonCapabilities value={['model_availability', 'host_models']}>
        <Palette
          config={config}
          current="hosted/model-a"
          currentEffort="high"
          currentWindow={0}
          recent={[]}
          choose={more.choose ?? vi.fn()}
          {...more}
        />
      </DaemonCapabilities>,
    );
  });
}

const connect = () =>
  [...container.querySelectorAll('button')].find(
    (button) => button.textContent === 'Connect your own provider',
  );
const addProviderButton = () =>
  [...container.querySelectorAll<HTMLButtonElement>('.palette-search button')].find(
    (button) => button.textContent === 'Add provider',
  );

it('offers the user’s own provider while no provider lists a model', async () => {
  const more = { openProviders: vi.fn(), close: vi.fn() };
  await openWith({ models: [], errors: [], unavailable: [] }, more);
  expect(container.querySelector('.palette-connect')?.textContent).toContain('No models available');
  // Nothing to choose, not even the thread's own model as recent.
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(0);
  expect(container.querySelector('.palette-group')).toBeNull();
  // Nor any model's settings beside it.
  expect(container.querySelector('.palette-footer')).toBeNull();
  expect(container.textContent).not.toContain('Reasoning effort');
  await act(async () => connect()!.click());
  expect(more.close).toHaveBeenCalledTimes(1);
  expect(more.openProviders).toHaveBeenCalledTimes(1);
});

it('keeps the thread’s own model beside the offer while no provider lists it but one may serve it', async () => {
  // Listed by none, yet a provider may serve a model it does not list: the
  // daemon cannot say it is unavailable, so the model and its settings stay.
  await openWith(
    { models: [], errors: [], unavailable: [] },
    { openProviders: vi.fn(), close: vi.fn() },
    null,
  );
  expect(connect()).toBeDefined();
  expect(options()).toContain('hosted/model-a');
  expect(container.querySelector('.palette-footer')).not.toBeNull();
});

it('keeps a favorite a provider may run unlisted, and its settings, while the thread’s own model is unavailable', async () => {
  localStorage.setItem('river-pilot-favorite-models', JSON.stringify(['hosted/model-b']));
  try {
    await openWith(
      { models: [], errors: [], unavailable: [] },
      { openProviders: vi.fn(), close: vi.fn() },
    );
    // The thread's own model goes; the favorite, which a provider may run unlisted, stays.
    expect(connect()).toBeDefined();
    expect(options()).toEqual(['hosted/model-b']);
    const row = () =>
      [...container.querySelectorAll<HTMLElement>('[role="option"]')].find(
        (option) => option.querySelector('strong')?.textContent === 'hosted/model-b',
      );
    await act(async () => row()!.click());
    expect(container.querySelector('.palette-footer')).not.toBeNull();
    expect(container.textContent).toContain('Reasoning effort');
    // Unfavorited, it stays as the pending choice, its settings beside it.
    await act(async () => row()!.querySelector<HTMLButtonElement>('.model-favorite')!.click());
    expect(options()).toEqual(['hosted/model-b']);
    expect(container.textContent).toContain('Reasoning effort');
  } finally {
    localStorage.removeItem('river-pilot-favorite-models');
  }
});

it('offers no provider of the user’s own while a provider lists models', async () => {
  await openWith(signedIn, { openProviders: vi.fn(), close: vi.fn() });
  expect(options()).toContain('model-a');
  expect(connect()).toBeUndefined();
});

it('keeps the thread’s own model, and offers no provider, while a listing failed', async () => {
  await openWith(
    { models: [], errors: [{ endpoint: 'hosted', error: 'connection refused' }], unavailable: [] },
    { openProviders: vi.fn(), close: vi.fn() },
  );
  expect(connect()).toBeUndefined();
  expect(container.querySelector('.palette-connect')).toBeNull();
  expect(options()).toContain('hosted/model-a');
  expect(notes()).toContain('connection refused');
});

it('offers sign-in instead of letting a recent model be applied before sign-in', async () => {
  await openWith(signedOut, { openProviders: vi.fn(), close: vi.fn(), recent: ['hosted/model-a'] });
  expect(options()).toEqual([]);
  expect(container.querySelector('[role="combobox"]')).not.toBeNull();
  expect(container.querySelector('.palette-footer')).toBeNull();
  expect(
    [...container.querySelectorAll('button')].find((button) => button.textContent === 'Apply')
      ?.disabled,
  ).toBe(true);
  // Nothing is listed meanwhile, so the user's own provider is offered too, and the
  // sign-in is named below.
  expect(connect()).toBeDefined();
  expect(notes()).toBe('Hosted: Sign in');
});

it.each([signedOut, { models: [], errors: [], unavailable: [] }])(
  'opens Add provider directly from the empty composer popover',
  async (list) => {
    const more = {
      openProviders: vi.fn(),
      addProvider: vi.fn(),
      close: vi.fn(),
      anchor: new DOMRect(),
    };
    await openWith(list, more);
    const row = container.querySelector<HTMLButtonElement>('.quick-model .quick-add-provider')!;
    expect(row.textContent).toContain('No models available');
    expect(document.activeElement).toBe(row);
    expect(container.querySelector('.quick-summary, .effort-slider, [role="combobox"]')).toBeNull();
    await act(async () => row.click());
    expect(more.close).toHaveBeenCalledOnce();
    expect(more.addProvider).toHaveBeenCalledOnce();
    expect(more.openProviders).not.toHaveBeenCalled();
  },
);

it('shows Add provider beside the search when models are listed and opens it on click', async () => {
  const composer = document.createElement('div');
  composer.className = 'thread-pane';
  composer.dataset.focused = '';
  const textarea = document.createElement('textarea');
  textarea.setAttribute('aria-label', 'Message');
  composer.append(textarea);
  document.body.append(composer);
  const focusSpy = vi.spyOn(textarea, 'focus');
  try {
    const more = { openProviders: vi.fn(), addProvider: vi.fn(), close: vi.fn() };
    await openWith(signedIn, more);
    const button = addProviderButton();
    expect(button).toBeDefined();
    expect(button!.disabled).toBe(false);
    await act(async () => button!.click());
    expect(more.close).toHaveBeenCalledTimes(1);
    expect(more.addProvider).toHaveBeenCalledTimes(1);
    expect(more.openProviders).not.toHaveBeenCalled();
    // Unmounting Palette after handing off to Settings must not refocus the composer behind it.
    await act(async () => root.render(null));
    expect(focusSpy).not.toHaveBeenCalled();
  } finally {
    composer.remove();
  }
});

it('keeps Add provider reachable when searching yields no matches or a listing fails', async () => {
  const searched = { openProviders: vi.fn(), addProvider: vi.fn(), close: vi.fn() };
  await openWith(signedIn, searched);
  const searchBox = container.querySelector<HTMLInputElement>('input[aria-label="Model search"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      searchBox,
      'unconfigured-provider-model',
    );
    searchBox.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(addProviderButton()).toBeDefined();
  await act(async () => addProviderButton()!.click());
  expect(searched.close).toHaveBeenCalledTimes(1);
  expect(searched.addProvider).toHaveBeenCalledTimes(1);

  const failed = { openProviders: vi.fn(), close: vi.fn() };
  await openWith(
    { models: [], errors: [{ endpoint: 'hosted', error: 'connection refused' }], unavailable: [] },
    failed,
  );
  const button = addProviderButton();
  expect(button).toBeDefined();
  await act(async () => button!.click());
  expect(failed.close).toHaveBeenCalledTimes(1);
  expect(failed.openProviders).toHaveBeenCalledTimes(1);
});

it('omits the Add provider button when the empty-state card is shown or on a linked host', async () => {
  const more = { openProviders: vi.fn(), addProvider: vi.fn(), close: vi.fn() };
  await openWith({ models: [], errors: [], unavailable: [] }, more);
  expect(addProviderButton()).toBeUndefined();
  await act(async () => connect()!.click());
  expect(more.close).toHaveBeenCalledOnce();
  expect(more.addProvider).toHaveBeenCalledOnce();
  expect(more.openProviders).not.toHaveBeenCalled();

  await openWith(signedIn, {
    host: 'peer-host',
    hostName: 'Remote',
    openProviders: vi.fn(),
    addProvider: vi.fn(),
    close: vi.fn(),
  });
  expect(addProviderButton()).toBeUndefined();
});

it('disables Add provider while a model selection is saving', async () => {
  let finish!: () => void;
  const more = {
    openProviders: vi.fn(),
    addProvider: vi.fn(),
    close: vi.fn(),
    choose: vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    ),
  };
  await openWith(signedIn, more);
  const applyButton = [
    ...container.querySelectorAll<HTMLButtonElement>('.palette-actions button'),
  ].find((button) => button.textContent === 'Apply')!;
  await act(async () => applyButton.click());
  expect(addProviderButton()!.disabled).toBe(true);
  await act(async () => addProviderButton()!.click());
  expect(more.addProvider).not.toHaveBeenCalled();
  expect(more.close).not.toHaveBeenCalled();
  await act(async () => finish());
});
