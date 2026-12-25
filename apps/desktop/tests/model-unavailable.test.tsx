// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { ThreadChat } from '../src/ThreadChat';
import { act as appAction, backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { createTranscriptCache } from '../src/transcripts';
import type { Availability } from '../src/model-availability';
import { defaultConfig, type Config, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
const handlers = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(event, handler);
    return () => handlers.delete(event);
  }),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));

/** What the host says of each model. */
let answers: Record<string, Availability>;
let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const openPalette = vi.fn();

const unserved: Availability = {
  available: false,
  reason: 'No provider here serves claude-opus-5-5.',
  default: 'hosted/gpt-5.5',
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  answers = { 'claude-opus-5-5': unserved, 'hosted/gpt-5.5': { available: true } };
  vi.mocked(backend).mockImplementation(async (method: string, params: object) => {
    if (method === 'model_availability')
      return answers[(params as { model: string }).model] ?? { available: null };
    // The host serves another model, so the chip names the thread's own as unavailable
    // rather than asking for a provider.
    if (method === 'models')
      return {
        models: [{ id: 'hosted/gpt-5.5', api: 'responses' }],
        errors: [],
      };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function idleThread(model: string): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'From the older app',
    cwd: '/tmp',
    model,
    effort: 'high',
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
}

async function mount(
  model: string,
  capabilities: string[] = ['model_availability'],
  config: Config = defaultConfig,
) {
  const thread = idleThread(model);
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const render = (current: Thread, currentConfig = config) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={capabilities}>
          <ThreadChat
            thread={current}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => current)}
            fail={fail}
            config={currentConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
  await render(thread);
  return { thread, render };
}

const input = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const chip = () => container.querySelector<HTMLButtonElement>('button[aria-label="Model"]')!;
const notice = () => container.querySelector('.model-unavailable-notice');
const button = (text: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (each) => each.textContent?.trim() === text,
  );

async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input(),
      value,
    );
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function press(key: string) {
  await act(async () => {
    input().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  });
}

const sends = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'compose_send')
    .map(([, args]) => (args as { message: { prompt: string } }).message.prompt);

it('marks a model nothing serves and asks for one when sending, keeping the draft', async () => {
  await mount('claude-opus-5-5');
  expect(backend).toHaveBeenCalledWith('model_availability', { model: 'claude-opus-5-5' });
  expect(chip().classList.contains('unavailable')).toBe(true);
  expect(chip().textContent).toContain('unavailable');
  expect(chip().title).toContain('No provider here serves claude-opus-5-5.');

  await type('carry on with the refactor');
  await press('Enter');
  expect(sends()).toEqual([]);
  expect(input().value).toBe('carry on with the refactor');
  expect(notice()?.textContent).toContain('claude-opus-5-5 isn’t served by any provider here.');
  expect(notice()?.textContent).toContain('Your message is kept.');
  expect(notice()?.textContent).not.toContain('sign-in');
  expect(button('Use hosted/gpt-5.5')).toBeDefined();
  // Nothing changed the thread's model.
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'set_model' }));

  // Escape puts the question away; the draft stays.
  await press('Escape');
  expect(notice()).toBeNull();
  expect(input().value).toBe('carry on with the refactor');
});

it('says when the model’s account is blocked, and where to appeal, as it keeps the draft', async () => {
  const appealUrl = 'https://svc.example/appeal';
  answers['claude-opus-5-5'] = {
    ...unserved,
    waiting: [],
    blocked: [{ label: 'Hosted', appealUrl }],
  };
  await mount('claude-opus-5-5');
  await type('carry on with the refactor');
  await press('Enter');
  expect(sends()).toEqual([]);
  expect(notice()?.textContent).toContain('Your Hosted account is blocked.');
  expect(notice()?.textContent).not.toContain('for a sign-in');
  expect(notice()?.querySelector('a')?.href).toBe(appealUrl);
});

it('switches to the model new threads take in one click, then sends', async () => {
  const { thread } = await mount('claude-opus-5-5');
  await type('carry on with the refactor');
  await press('Enter');
  await act(async () => button('Use hosted/gpt-5.5')!.click());
  expect(appAction).toHaveBeenCalledWith({
    action: 'set_model',
    id: thread.id,
    model: 'hosted/gpt-5.5',
    effort: 'high',
    contextWindow: null,
  });
  expect(sends()).toEqual(['carry on with the refactor']);
  expect(notice()).toBeNull();
});

it('only offers the picker when the default is not served either', async () => {
  answers['claude-opus-5-5'] = { ...unserved, waiting: ['Hosted'], default: null };
  await mount('claude-opus-5-5');
  await type('carry on');
  await press('Enter');
  expect(notice()?.textContent).toContain('Hosted waits for a sign-in.');
  expect(button('Use hosted/gpt-5.5')).toBeUndefined();
  await act(async () => button('Choose model…')!.click());
  expect(openPalette).toHaveBeenCalledTimes(1);
  expect(notice()).toBeNull();
  expect(sends()).toEqual([]);
  expect(input().value).toBe('carry on');
});

it('sends as before while the host serves the model, cannot say, or is too old to ask', async () => {
  answers['claude-opus-5-5'] = { available: null };
  for (const [model, capabilities] of [
    ['hosted/gpt-5.5', ['model_availability']],
    ['claude-opus-5-5', ['model_availability']],
    ['claude-opus-5-5', []],
  ] as const) {
    vi.mocked(invoke).mockClear();
    vi.mocked(backend).mockClear();
    await mount(model, [...capabilities]);
    expect(chip().classList.contains('unavailable')).toBe(false);
    await type(`hello from ${model}`);
    await press('Enter');
    expect(sends()).toEqual([`hello from ${model}`]);
    expect(notice()).toBeNull();
    if (capabilities.length === 0)
      expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
    await act(async () => root.render(null));
  }
});

it('lets the thread go once the model changes to one that is served', async () => {
  const { thread, render } = await mount('claude-opus-5-5');
  await type('carry on');
  await press('Enter');
  expect(notice()).not.toBeNull();
  await render({ ...thread, model: 'hosted/gpt-5.5' });
  expect(notice()).toBeNull();
  expect(chip().classList.contains('unavailable')).toBe(false);
  await press('Enter');
  expect(sends()).toEqual(['carry on']);
});

it('asks again when a sign-in changes, and lets the send go once the model is served', async () => {
  await mount('claude-opus-5-5');
  expect(chip().classList.contains('unavailable')).toBe(true);
  // The hosted service signs in, and now serves the model.
  answers['claude-opus-5-5'] = { available: true };
  await act(async () => handlers.get('river-pilot-sign-in')!({ payload: { account: 'hosted' } }));
  expect(chip().classList.contains('unavailable')).toBe(false);
  await type('carry on');
  await press('Enter');
  expect(sends()).toEqual(['carry on']);
  expect(notice()).toBeNull();
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}

it('keeps the composer locked from Use until that one message is sent', async () => {
  const { thread, render } = await mount('claude-opus-5-5');
  await type('carry on with the refactor');
  await press('Enter');
  const switched = deferred<unknown>();
  vi.mocked(appAction).mockImplementationOnce(() => switched.promise as never);
  await act(async () => button('Use hosted/gpt-5.5')!.click());
  // The host's new model arrives before its reply to set_model.
  await render({ ...thread, model: 'hosted/gpt-5.5' });
  expect(input().readOnly).toBe(true);
  // Send pressed meanwhile waits for the switch's send, then reads the
  // composer, which that send emptied: nothing more is sent.
  await press('Enter');
  expect(sends()).toEqual([]);
  await act(async () => switched.resolve({}));
  expect(sends()).toEqual(['carry on with the refactor']);
  expect(input().readOnly).toBe(false);
  expect(input().value).toBe('');
});

it('keeps the newest answer when an older one arrives after it', async () => {
  const config = { ...defaultConfig, defaultModel: 'out-of-order-default' };
  const before = deferred<unknown>();
  vi.mocked(backend).mockImplementationOnce(() => before.promise as never);
  await mount('claude-opus-5-5', ['model_availability'], config);
  // A sign-in asks again; this answer comes first.
  answers['claude-opus-5-5'] = { available: true };
  await act(async () => handlers.get('river-pilot-sign-in')!({ payload: { account: 'hosted' } }));
  expect(chip().classList.contains('unavailable')).toBe(false);
  // The question asked before the sign-in answers last, and is dropped.
  await act(async () => before.resolve(unserved));
  expect(chip().classList.contains('unavailable')).toBe(false);
  // A view opened again shows the newest answer while it asks once more.
  await act(async () => root.render(null));
  vi.mocked(backend).mockImplementationOnce(() => new Promise(() => {}));
  await mount('claude-opus-5-5', ['model_availability'], config);
  expect(chip().classList.contains('unavailable')).toBe(false);
});

it('offers the default the host takes now, after the default changes', async () => {
  const { thread, render } = await mount('claude-opus-5-5');
  answers['claude-opus-5-5'] = { ...unserved, default: 'hosted/GLM-5.3' };
  await render(thread, { ...defaultConfig, defaultModel: 'hosted/GLM-5.3' });
  await type('carry on');
  await press('Enter');
  expect(button('Use hosted/GLM-5.3')).toBeDefined();
  expect(button('Use hosted/gpt-5.5')).toBeUndefined();
});

it('asks for a provider in the chip while no provider lists a model', async () => {
  vi.mocked(backend).mockImplementation(async (method: string, params: object) => {
    if (method === 'model_availability')
      return answers[(params as { model: string }).model] ?? { available: null };
    if (method === 'models') return { models: [], errors: [] };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  await mount('claude-opus-5-5', ['model_availability'], {
    ...defaultConfig,
    providers: [
      {
        id: 'empty',
        name: 'Empty',
        api: 'responses',
        baseUrl: 'https://empty.test/v1',
        credential: 'none',
      },
    ],
  });
  expect(chip().textContent).toBe('Connect a provider');
  expect(chip().textContent).not.toContain('claude-opus-5-5');
  // The chip opens the model menu, which offers the user's own provider.
  await act(async () => chip().click());
  expect(openPalette).toHaveBeenCalled();
});

it('names the thread’s model in the chip while a listing failed', async () => {
  vi.mocked(backend).mockImplementation(async (method: string, params: object) => {
    if (method === 'model_availability')
      return answers[(params as { model: string }).model] ?? { available: null };
    if (method === 'models')
      return { models: [], errors: [{ endpoint: 'empty', error: 'connection refused' }] };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  await mount('claude-opus-5-5', ['model_availability'], {
    ...defaultConfig,
    providers: [
      {
        id: 'empty',
        name: 'Empty',
        api: 'responses',
        baseUrl: 'https://failing.test/v1',
        credential: 'none',
      },
    ],
  });
  expect(chip().textContent).toContain('Claude Opus 5.5');
  expect(chip().textContent).not.toContain('Connect a provider');
});

it('names the thread’s model in the chip while a provider waits for its sign-in', async () => {
  vi.mocked(backend).mockImplementation(async (method: string, params: object) => {
    if (method === 'model_availability')
      return answers[(params as { model: string }).model] ?? { available: null };
    if (method === 'models')
      return {
        models: [],
        errors: [],
        unavailable: [{ provider: 'empty', reason: 'Sign in to Empty in Settings' }],
      };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  await mount('claude-opus-5-5', ['model_availability'], {
    ...defaultConfig,
    providers: [
      {
        id: 'empty',
        name: 'Empty',
        api: 'responses',
        baseUrl: 'https://signed-out.test/v1',
        credential: 'session:empty',
      },
    ],
  });
  expect(chip().textContent).toContain('Claude Opus 5.5');
  expect(chip().textContent).not.toContain('Connect a provider');
});

it('keeps the model list lazy when the thread model is served or the thread is still provisional', async () => {
  const freshConfig: Config = {
    ...defaultConfig,
    providers: [
      {
        id: 'lazy-check',
        name: 'Lazy Check',
        api: 'responses',
        baseUrl: 'https://lazy-check.test/v1',
        credential: 'none',
      },
    ],
  };
  await mount('hosted/gpt-5.5', ['model_availability'], freshConfig);
  expect(backend).toHaveBeenCalledWith('model_availability', { model: 'hosted/gpt-5.5' });
  expect(backend).not.toHaveBeenCalledWith('models', expect.anything());
  await act(async () => root.render(null));

  // A provisional thread carrying an unserved placeholder default must not
  // query availability or eagerly list models before the host confirms its model.
  vi.mocked(backend).mockClear();
  const thread: Thread = { ...idleThread('claude-opus-5-5'), provisional: {} };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const render = (current: Thread) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={['model_availability']}>
          <ThreadChat
            thread={current}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => current)}
            fail={fail}
            config={freshConfig}
            openPalette={openPalette}
          />
        </DaemonCapabilities>,
      ),
    );
  await render(thread);
  expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
  expect(backend).not.toHaveBeenCalledWith('models', expect.anything());
  expect(chip().classList.contains('unavailable')).toBe(false);

  // Once confirmed with the host's served model, availability checks that model
  // and still keeps the full model catalog lazy.
  await render({ ...thread, model: 'hosted/gpt-5.5', provisional: undefined });
  expect(backend).toHaveBeenCalledWith('model_availability', { model: 'hosted/gpt-5.5' });
  expect(backend).not.toHaveBeenCalledWith('models', expect.anything());
});
