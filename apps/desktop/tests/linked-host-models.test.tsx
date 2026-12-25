// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { LinkError } from '../src/linkError';
import type { Availability } from '../src/model-availability';
import { ensureModelCatalog } from '../src/model-catalog';
import { modelEfforts } from '../src/models';
import { Palette, unservedOn } from '../src/Palette';
import { StatusBar } from '../src/StatusBar';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Config, type ModelList, type Thread } from '../src/types';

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
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  CopyValue: ({ children }: { children?: ReactNode }) => children,
}));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));

/**
 * This window's daemon runs on the Mac, signed in to ChatGPT; the thread
 * runs on the linked host vm-ada, whose providers are Hosted's alone.
 */
const config: Config = {
  ...defaultConfig,
  defaultModel: 'chatgpt/gpt-6.2-astra',
  providers: [
    {
      id: 'chatgpt',
      name: 'ChatGPT',
      api: 'responses',
      baseUrl: 'https://chatgpt.com/backend-api/codex',
      credential: 'session:chatgpt',
    },
    {
      id: 'hosted',
      name: 'Hosted',
      api: 'responses',
      baseUrl: 'https://hosted.example/v1',
      credential: 'session:hosted',
    },
  ],
};
const mac: ModelList = {
  models: [
    {
      id: 'chatgpt/gpt-6.2-astra',
      model: 'gpt-6.2-astra',
      provider: 'chatgpt',
      providerName: 'ChatGPT',
      api: 'responses',
    },
    {
      id: 'hosted/hosted-model',
      model: 'hosted-model',
      provider: 'hosted',
      api: 'responses',
      efforts: ['low', 'high'],
    },
  ],
  errors: [],
  providers: ['chatgpt', 'hosted'],
};
const vm: ModelList = {
  models: [
    {
      id: 'hosted-messages/hosted-model',
      model: 'hosted-model',
      provider: 'hosted-messages',
      providerName: 'Hosted Messages',
      api: 'messages',
    },
    {
      id: 'hosted/hosted-model',
      model: 'hosted-model',
      provider: 'hosted',
      providerName: 'Hosted',
      api: 'responses',
      // The host configures its provider of the same id apart.
      efforts: [],
    },
  ],
  errors: [],
  providers: ['hosted', 'hosted-messages'],
};
const ASTRA = 'chatgpt/gpt-6.2-astra';
const VM_REASON = 'No provider "chatgpt" is configured on vm-ada.';
const ROUTE_ERROR =
  'No provider "chatgpt" is configured on vm-ada, and none of the providers there (hosted, hosted-messages) lists "chatgpt/gpt-6.2-astra"';

/** Whether the linked host serves the ChatGPT model yet, as once it is signed in. */
let vmServesAstra: boolean;
/** The answer the linked host gives the next question about the ChatGPT model, when held. */
let nextAnswer: Promise<Availability> | undefined;
/** Whether the linked host's link is down, so a call to it fails as the link's. */
let vmDown: boolean;
let container: HTMLDivElement;
let root: Root;
const choose = vi.fn();
const close = vi.fn();
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const storage = new Map<string, string>([
    ['river-pilot-favorite-models', JSON.stringify([ASTRA])],
  ]);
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
  setHostsForTest({
    self: { id: 'mac-host', name: 'the Mac' },
    hosts: [
      {
        id: 'vm-host',
        name: 'vm-ada',
        state: 'connected',
        data: 'up',
        daemon: { capabilities: ['model_availability', 'refresh_models'] },
      },
    ],
  });
  // Each host answers from its own providers.
  vi.mocked(backend).mockImplementation(async (method: string, params: object) => {
    const { host, model } = params as { host?: string; model?: string };
    if (host && host !== 'vm-host') throw new Error(`unexpected host ${host}`);
    if (host && vmDown) throw new LinkError('vm-ada is offline');
    if (method === 'models') return host ? vm : mac;
    if (method === 'model_route') {
      if (host && model === ASTRA) throw new Error(ROUTE_ERROR);
      const [provider, id] = model!.split('/');
      return {
        provider,
        providerName: provider === 'chatgpt' ? 'ChatGPT' : 'Hosted',
        model: id,
        baseUrl: host ? 'https://vm.hosted.example/v1' : 'https://chatgpt.com/backend-api/codex',
        api: 'Responses',
        auth: 'session',
      };
    }
    if (method === 'model_availability' && host && model === ASTRA && nextAnswer) {
      const answer = nextAnswer;
      nextAnswer = undefined;
      return answer;
    }
    if (method === 'model_availability')
      return host
        ? model === ASTRA && !vmServesAstra
          ? { available: false, reason: VM_REASON, waiting: [], default: 'hosted/hosted-model' }
          : { available: true }
        : { available: true };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  vmServesAstra = false;
  nextAnswer = undefined;
  vmDown = false;
  choose.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  setHostsForTest({});
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const options = () => [...container.querySelectorAll<HTMLElement>('[role="option"]')];
/** The picker's row for the model reference `id`, by its star's label. */
const option = (id: string) =>
  options().find((each) => each.querySelector(`button[aria-label="Favorite ${id}"]`));
const button = (text: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (each) => each.textContent?.trim() === text,
  );

async function renderPalette(capabilities: string[], host?: string) {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <Palette
          config={config}
          host={host}
          hostName={host ? 'vm-ada' : undefined}
          current={ASTRA}
          currentEffort="high"
          currentWindow={null}
          recent={[]}
          choose={choose}
          close={close}
        />
      </DaemonCapabilities>,
    ),
  );
}

async function key(name: string) {
  await act(async () => {
    container
      .querySelector('input')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }));
  });
}

it('offers a linked-host thread that host’s models, and never this computer’s ChatGPT', async () => {
  await renderPalette(['refresh_models', 'host_models'], 'vm-host');
  expect(backend).toHaveBeenCalledWith('models', { host: 'vm-host' });
  expect(backend).not.toHaveBeenCalledWith('models', {});
  // The host's Hosted models are offered, in its providers' order.
  expect(option('hosted/hosted-model')?.getAttribute('aria-disabled')).toBeNull();
  expect(option('hosted-messages/hosted-model')?.getAttribute('aria-disabled')).toBeNull();
  // The ChatGPT model, a favorite and the thread's own, shows why it is not
  // there, and cannot be applied.
  const astra = option(ASTRA)!;
  expect(options().filter((each) => each.textContent?.includes('gpt-6.2-astra'))).toHaveLength(1);
  expect(astra.getAttribute('aria-disabled')).toBe('true');
  expect(astra.textContent).toContain('ChatGPT isn’t set up on vm-ada');
  expect(astra.getAttribute('aria-selected')).toBe('true');
  expect(button('Apply')!.disabled).toBe(true);
  expect(container.querySelector('.palette-hint')?.textContent).toBe(
    'ChatGPT isn’t set up on vm-ada',
  );
  await key('Enter');
  expect(choose).not.toHaveBeenCalled();
  // Clicking it chooses nothing; the keys move past it to a model the host runs.
  await act(async () => astra.click());
  expect(astra.getAttribute('aria-selected')).toBe('true');
  await key('ArrowDown');
  const next = options().find((each) => each.getAttribute('aria-selected') === 'true')!;
  expect(next.getAttribute('aria-disabled')).toBeNull();
  await key('ArrowUp');
  expect(next.getAttribute('aria-selected')).toBe('true');
  await act(async () => button('Apply')!.click());
  expect(choose).toHaveBeenCalledOnce();
  expect(choose.mock.calls[0][0]).toMatch(/^hosted(-messages)?\/hosted-model$/);
});

it('offers a thread on this computer its own models, ChatGPT’s among them', async () => {
  await renderPalette(['refresh_models', 'host_models']);
  // Its list may be cached already; it is never the linked host's.
  expect(backend).not.toHaveBeenCalledWith('models', { host: 'vm-host' });
  expect(option('hosted-messages/hosted-model')).toBeUndefined();
  const astra = option(ASTRA)!;
  expect(astra.getAttribute('aria-disabled')).toBeNull();
  expect(button('Apply')!.disabled).toBe(false);
  await act(async () => button('Apply')!.click());
  expect(choose).toHaveBeenCalledWith(ASTRA, 'high', null, expect.anything());
});

it('says so, rather than list this computer’s models, when its daemon cannot ask the host', async () => {
  await renderPalette(['refresh_models'], 'vm-host');
  expect(backend).not.toHaveBeenCalledWith('models', expect.anything());
  expect(option('hosted/hosted-model')).toBeUndefined();
  expect(container.querySelector('.palette-errors')?.textContent).toContain(
    'from before it could list another host’s models',
  );
});

it('marks only a reference to a provider this computer has and the host lacks', () => {
  for (const [model, reason] of [
    [ASTRA, 'ChatGPT isn’t set up on vm-ada'],
    ['hosted/unlisted', undefined],
    ['hosted-messages/hosted-model', undefined],
    ['gpt-6.2-astra', undefined],
    ['vendor/model', undefined],
  ] as const)
    expect(unservedOn(config, vm, 'vm-ada', model), model).toBe(reason);
  expect(unservedOn(config, undefined, 'vm-ada', ASTRA)).toBeUndefined();
  // A host from before it named its providers: the ones its list names.
  expect(
    unservedOn(config, { ...vm, providers: undefined }, 'vm-ada', 'hosted/unlisted'),
  ).toBeUndefined();
  expect(unservedOn(config, { ...vm, providers: undefined }, 'vm-ada', ASTRA)).toBe(
    'ChatGPT isn’t set up on vm-ada',
  );
  // A provider there that lists the id the reference reads as serves it bare.
  const gateway: ModelList = {
    models: [
      {
        id: 'gateway/chatgpt/gpt-6.2-astra',
        model: 'chatgpt/gpt-6.2-astra',
        provider: 'gateway',
        api: 'responses',
      },
    ],
    errors: [],
    providers: ['gateway', 'hosted'],
  };
  expect(unservedOn(config, gateway, 'vm-ada', ASTRA)).toBeUndefined();
  // Nor one it leaves out of the picker's list, as a dated snapshot beside
  // its alias, which it routes all the same.
  expect(unservedOn(config, gateway, 'vm-ada', 'chatgpt/gpt-6.2-astra-2026-11-25')).toBeUndefined();
  // A host with one provider sends it every model.
  expect(unservedOn(config, { ...vm, providers: ['hosted'] }, 'vm-ada', ASTRA)).toBeUndefined();
  // Nor is it sure while a provider there could not be listed.
  const failing = { ...vm, errors: [{ endpoint: 'hosted-messages', error: 'refused' }] };
  expect(unservedOn(config, failing, 'vm-ada', ASTRA)).toBeUndefined();
});

function linkedThread(model: string): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'On the VM',
    cwd: '/home/ada/code',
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
    host: 'vm-host',
  };
}

async function mountChat(thread: Thread, capabilities: string[]) {
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={config}
          openPalette={vi.fn()}
        />
      </DaemonCapabilities>,
    ),
  );
}

const input = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const chip = () => container.querySelector<HTMLButtonElement>('button[aria-label="Model"]')!;
const notice = () => container.querySelector('.model-unavailable-notice');
const sends = () => vi.mocked(invoke).mock.calls.filter(([command]) => command === 'compose_send');
const sentPrompts = () =>
  sends().map(([, args]) => (args as { message: { prompt: string } }).message.prompt);

async function typeText(text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input(),
      text,
    );
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function typeAndSend(text: string) {
  await typeText(text);
  await act(async () => {
    input().dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
  });
}

it('holds a send whose model the thread’s linked host does not serve, naming the host', async () => {
  await mountChat(linkedThread(ASTRA), ['model_availability', 'host_models']);
  // Asked of the host that runs the thread, not of this computer, which serves it.
  expect(backend).toHaveBeenCalledWith('model_availability', { model: ASTRA, host: 'vm-host' });
  expect(backend).not.toHaveBeenCalledWith('model_availability', { model: ASTRA });
  expect(chip().classList.contains('unavailable')).toBe(true);
  expect(chip().title).toContain(VM_REASON);
  await typeAndSend('carry on on the VM');
  expect(sends()).toEqual([]);
  expect(input().value).toBe('carry on on the VM');
  expect(notice()?.textContent).toContain(`${ASTRA} isn’t served by any provider on vm-ada.`);
  // The model new threads take there, named from that host's list.
  expect(button('Use hosted-model · Hosted')).toBeDefined();
});

it('sends as before on a linked host that serves the model, or when this daemon cannot ask', async () => {
  for (const [model, capabilities] of [
    ['hosted/hosted-model', ['model_availability', 'host_models']],
    [ASTRA, ['model_availability']],
  ] as const) {
    vi.mocked(invoke).mockClear();
    vi.mocked(backend).mockClear();
    await mountChat(linkedThread(model), [...capabilities]);
    expect(chip().classList.contains('unavailable')).toBe(false);
    await typeAndSend(`hello from ${model}`);
    expect(sends()).toHaveLength(1);
    expect(notice()).toBeNull();
    if (!(capabilities as readonly string[]).includes('host_models'))
      expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
    await act(async () => root.render(null));
  }
});

async function renderStatusBar(
  thread: Thread,
  capabilities: string[],
  openEndpoints: () => void = () => {},
) {
  await act(async () =>
    root.render(
      <DaemonCapabilities value={capabilities}>
        <StatusBar
          attach={{ state: 'local' }}
          refreshAll={() => {}}
          openHosts={() => {}}
          thread={thread}
          threads={[thread]}
          config={config}
          home=""
          fail={fail}
          openEndpoints={openEndpoints}
        />
      </DaemonCapabilities>,
    ),
  );
}

const modelBackend = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Model backend"]')!;

it('routes a linked-host thread’s model on that host, a reference included', async () => {
  await renderStatusBar(linkedThread(ASTRA), ['host_models']);
  expect(backend).toHaveBeenCalledWith('model_route', { model: ASTRA, host: 'vm-host' });
  // Not this computer's ChatGPT: the host has none.
  expect(modelBackend().textContent).toBe('Route unavailable');
  expect(modelBackend().title).toContain(ROUTE_ERROR);
  await renderStatusBar(linkedThread('hosted/hosted-model'), ['host_models']);
  // The bar names the provider; where it goes is the tooltip's and the popover's.
  expect(modelBackend().textContent).toBe('Hosted');
  expect(modelBackend().title).toContain('Responses API → vm.hosted.example');
  const openSettings = vi.fn();
  await renderStatusBar(linkedThread('hosted/hosted-model'), ['host_models'], openSettings);
  await act(async () => modelBackend().click());
  // A click says which host routes the model, not this computer's Settings at once.
  expect(openSettings).not.toHaveBeenCalled();
  const popover = document.querySelector<HTMLElement>('.backend-menu')!;
  expect(popover.textContent).toContain('https://vm.hosted.example/v1');
  expect(popover.textContent).toContain('vm-ada');
  // Its action says whose providers Settings holds.
  expect(popover.querySelector('[role="menuitem"]')!.textContent).toContain('this computer');
  await act(async () => popover.querySelector<HTMLButtonElement>('[role="menuitem"]')!.click());
  expect(openSettings).toHaveBeenCalledTimes(1);
  expect(document.querySelector('.backend-menu')).toBeNull();
});

it('names this computer’s provider for its own thread at once', async () => {
  await renderStatusBar({ ...linkedThread(ASTRA), host: 'mac-host' }, ['host_models']);
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(modelBackend().textContent).toBe('ChatGPT');
  expect(modelBackend().title).toContain('chatgpt.com');
});

it('keeps each host’s efforts apart, though their providers share an id', async () => {
  await renderPalette(['refresh_models', 'host_models']);
  await act(async () => container.querySelector<HTMLButtonElement>('.palette-refresh')!.click());
  await renderPalette(['refresh_models', 'host_models'], 'vm-host');
  await act(async () => container.querySelector<HTMLButtonElement>('.palette-refresh')!.click());
  expect(backend).toHaveBeenCalledWith('models', { refresh: true, host: 'vm-host' });
  expect(modelEfforts('hosted/hosted-model')).toEqual(['low', 'high']);
  expect(modelEfforts('hosted/hosted-model', 'vm-host')).toEqual([]);
});

it('labels a thread with the window the host that runs it gives its model', async () => {
  const window = () => chip().title.split(' · ')[2];
  // A provider vm-ada has and this computer lacks: read here, the reference
  // would name no provider and take the generic 200K.
  const model = 'hosted-messages/claude-opus-5-5';
  // Before this window can list the host's models: its provider is taken as the host's.
  await mountChat(linkedThread(model), ['model_availability']);
  expect(chip().textContent).toBe('Claude Opus 5.5high');
  expect(chip().title).toContain(`${model} · high · 1M`);
  // Once it has, by the providers that list names.
  await act(async () => ensureModelCatalog(config, 'vm-host'));
  await mountChat(linkedThread(model), ['model_availability', 'host_models']);
  expect(window()).toBe('1M');
  // The chip names the window only when the user chose one other than the model's default.
  const shown = () => chip().querySelector('.model-button-window')?.textContent;
  expect(shown()).toBeUndefined();
  await mountChat({ ...linkedThread(model), contextWindow: 1_000_000 }, [
    'model_availability',
    'host_models',
  ]);
  expect(shown()).toBeUndefined();
  await mountChat({ ...linkedThread(model), contextWindow: 200_000 }, [
    'model_availability',
    'host_models',
  ]);
  expect(shown()).toBe('200K');
  // A provider the host lacks: it reads the reference whole, as its daemon does.
  await mountChat(linkedThread('chatgpt/claude-opus-5-5'), ['model_availability', 'host_models']);
  expect(window()).toBe('200K');
  // A thread here reads its model by this computer's providers.
  const here = (model: string) => ({ ...linkedThread(model), host: 'mac-host' });
  await mountChat(here('chatgpt/claude-opus-5-5'), ['model_availability', 'host_models']);
  expect(window()).toBe('1M');
  await mountChat(here(model), ['model_availability', 'host_models']);
  expect(window()).toBe('200K');
});

it('unblocks Send once the host signs in on its own, without restarting the window', async () => {
  await mountChat(linkedThread(ASTRA), ['model_availability', 'host_models']);
  expect(chip().classList.contains('unavailable')).toBe(true);
  // Signed in on the host itself: nothing reaches this window.
  vmServesAstra = true;
  vi.mocked(backend).mockClear();
  await typeAndSend('carry on now');
  // Send asked the host afresh rather than hold the message on the old answer.
  expect(backend).toHaveBeenCalledWith('model_availability', { model: ASTRA, host: 'vm-host' });
  expect(sends()).toHaveLength(1);
  expect(notice()).toBeNull();
  expect(chip().classList.contains('unavailable')).toBe(false);
});

it('holds Send while the host, asked afresh, still serves nothing', async () => {
  await mountChat(linkedThread(ASTRA), ['model_availability', 'host_models']);
  vi.mocked(backend).mockClear();
  await typeAndSend('carry on now');
  expect(backend).toHaveBeenCalledWith('model_availability', { model: ASTRA, host: 'vm-host' });
  expect(sends()).toEqual([]);
  expect(notice()?.textContent).toContain('on vm-ada');
});

it('asks the host again when it reports its own sign-ins or settings changed', async () => {
  await mountChat(linkedThread(ASTRA), ['model_availability', 'host_models']);
  expect(chip().classList.contains('unavailable')).toBe(true);
  vmServesAstra = true;
  // This computer's own sign-ins say nothing of the host's.
  vi.mocked(backend).mockClear();
  await act(async () => handlers.get('river-pilot-sign-in')!({ payload: { account: 'hosted' } }));
  expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
  expect(chip().classList.contains('unavailable')).toBe(true);
  // Another host's report says nothing of this one's either.
  await act(async () =>
    handlers.get('river-pilot-host-models')!({ payload: { host: 'elsewhere' } }),
  );
  expect(chip().classList.contains('unavailable')).toBe(true);
  await act(async () => handlers.get('river-pilot-host-models')!({ payload: { host: 'vm-host' } }));
  expect(chip().classList.contains('unavailable')).toBe(false);
});

it('routes the model again once the linked host is back', async () => {
  vmDown = true;
  const thread = linkedThread('hosted-messages/hosted-model');
  setHostsForTest({
    self: { id: 'mac-host', name: 'the Mac' },
    hosts: [
      { id: 'vm-host', name: 'vm-ada', state: 'reconnecting', since: new Date().toISOString() },
    ],
  });
  await renderStatusBar(thread, ['host_models']);
  expect(modelBackend().textContent).toBe('Resolving route…');
  vmDown = false;
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac-host', name: 'the Mac' },
      hosts: [{ id: 'vm-host', name: 'vm-ada', state: 'connected', data: 'up' }],
    }),
  );
  expect(modelBackend().textContent).toBe('Hosted');
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => {
    resolve = accept;
  });
  return { promise, resolve };
}

for (const served of [true, false])
  it(`holds the composer while the host is asked, then ${served ? 'sends' : 'keeps'} the message when it ${served ? 'serves' : 'still does not serve'} the model`, async () => {
    await mountChat(linkedThread(ASTRA), ['model_availability', 'host_models']);
    expect(chip().classList.contains('unavailable')).toBe(true);
    const answer = deferred<Availability>();
    nextAnswer = answer.promise;
    await typeAndSend('the message Send was pressed on');
    expect(nextAnswer).toBeUndefined();
    // A send like any other: the composer is locked until it settles, so
    // nothing typed meanwhile can take the message's place.
    expect(input().readOnly).toBe(true);
    expect(notice()).not.toBeNull();
    await act(async () =>
      answer.resolve(
        served
          ? { available: true }
          : { available: false, reason: VM_REASON, waiting: [], default: 'hosted/hosted-model' },
      ),
    );
    expect(input().readOnly).toBe(false);
    expect(sentPrompts()).toEqual(served ? ['the message Send was pressed on'] : []);
    expect(input().value).toBe(served ? '' : 'the message Send was pressed on');
    expect(notice() !== null).toBe(!served);
  });
