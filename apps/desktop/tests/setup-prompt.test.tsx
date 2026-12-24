// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ChatgptAccount, ChatgptStatus } from '../src/ChatgptControls';
import { needsSetup, setupError, setupPreset, SetupPrompt } from '../src/SetupPrompt';
import { defaultConfig, type ProviderPreset } from '../src/types';

const native = vi.hoisted(() => ({
  status: null as unknown as ChatgptStatus,
  calls: [] as [string, Record<string, unknown> | undefined][],
  handlers: new Map<string, () => void>(),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    native.calls.push([command, args]);
    if (command === 'sign_in_status') return { ...native.status };
    if (command === 'vendor_sign_ins') return ['openai'];
    if (command === 'sign_in_begin') {
      native.status.pending = true;
      return null;
    }
    if (command === 'sign_in_cancel') {
      native.status.pending = false;
      return null;
    }
    throw new Error(`unexpected command ${command}`);
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    native.handlers.set(event, handler);
    return () => native.handlers.delete(event);
  }),
}));

const preset = (overrides: Partial<ProviderPreset>): ProviderPreset => ({
  id: 'preset',
  name: 'Preset',
  description: '',
  connect: 'key',
  default: false,
  order: 100,
  providers: [],
  ...overrides,
});

const hosted = preset({
  id: 'hosted',
  name: 'Hosted',
  connect: 'sign-in',
  signIn: 'hosted',
  oauth: { name: 'Hosted', issuer: 'https://auth.example/tenant', clientId: 'river-pilot' },
  firstRun: true,
  experimental: true,
  notice: 'Billed apart from your plan.',
  order: 5,
  providers: [
    {
      id: 'hosted',
      name: 'Hosted',
      api: 'responses',
      baseUrl: 'https://api.example/v1',
      auth: 'bearer',
      credential: 'session:hosted',
    },
  ],
});
const chatgptPreset = preset({
  id: 'chatgpt',
  name: 'ChatGPT',
  connect: 'sign-in',
  signIn: 'chatgpt',
  order: 10,
});
const keyed = preset({ id: 'keyed', name: 'Keyed', order: 20 });
const claude = preset({
  id: 'claude',
  name: 'Claude',
  connect: 'sign-in',
  signIn: 'claude',
  oauth: { name: 'Claude', issuer: 'https://claude.ai', clientId: 'x' },
  order: 35,
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  native.status = {
    signedIn: false,
    ready: false,
    requiresReauth: false,
    email: null,
    plan: null,
    pending: false,
    error: null,
  };
  native.calls.length = 0;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const chatgptAccount = (): ChatgptAccount => ({
  status: { ...native.status },
  phase: null,
  error: '',
  act: vi.fn(async () => true),
});

async function mount(props: Partial<Parameters<typeof SetupPrompt>[0]> = {}) {
  const calls = {
    setUp: vi.fn<(patch: Record<string, unknown>) => Promise<void>>(async () => {}),
    providers: vi.fn(),
    started: vi.fn(),
    released: vi.fn(),
    dismiss: vi.fn(),
    fail: vi.fn(),
  };
  await act(async () =>
    root.render(
      <SetupPrompt
        config={{ ...defaultConfig, providers: [] }}
        presets={[hosted, chatgptPreset, keyed, claude]}
        waiting={[]}
        chatgpt={chatgptAccount()}
        chatgptOffered
        needed
        {...calls}
        {...props}
      />,
    ),
  );
  return calls;
}

const buttons = () => [...container.querySelectorAll('button')].map((button) => button.textContent);
const button = (text: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (each) => each.textContent === text,
  )!;
const status = () => container.querySelector('[role="status"]')?.textContent;

it('is called for after first run while nothing serves the default or a model in its place', () => {
  const unserved = { available: false, default: null };
  expect(needsSetup({ welcomeDismissed: true, ask: true, answer: unserved, providers: 0 })).toBe(
    true,
  );
  // First run has its own setup.
  expect(needsSetup({ welcomeDismissed: false, ask: true, answer: unserved, providers: 0 })).toBe(
    false,
  );
  // A model new threads take in its place, or one served, needs none.
  for (const answer of [
    { available: false, default: 'hosted/model' },
    { available: true },
    { available: null },
    undefined,
  ])
    expect(needsSetup({ welcomeDismissed: true, ask: true, answer, providers: 0 })).toBe(false);
  // A daemon too old to say: only when no provider is set up at all.
  expect(needsSetup({ welcomeDismissed: true, ask: false, answer: undefined, providers: 0 })).toBe(
    true,
  );
  expect(needsSetup({ welcomeDismissed: true, ask: false, answer: undefined, providers: 2 })).toBe(
    false,
  );
});

it('prefers the first-run sign-in and falls back to a supported preset on older hosts', () => {
  const api = { ...hosted, id: 'hosted-api', signIn: 'hosted-api', firstRun: false };
  expect(setupPreset([api, chatgptPreset, hosted], true, [])).toBe(hosted);
  expect(setupPreset([keyed, claude, chatgptPreset], true, [])).toBe(chatgptPreset);
  expect(setupPreset([keyed, claude], false, [])).toBeUndefined();
});

it('offers a primary sign-in and a link to provider settings, with a separate dismiss control', async () => {
  const calls = await mount({ waiting: ['Hosted'] });
  expect(container.querySelector('h3')?.textContent).toBe('Set up a model provider');
  expect(container.textContent).toContain('Hosted waits for a sign-in.');
  expect(buttons()).toEqual(['×', 'Continue with Hosted', 'Use other providers']);
  // A preset's notice shows before its sign-in, as Settings shows it.
  expect(container.querySelector('[data-notice="hosted"]')?.textContent).toBe(
    'Experimental. Billed apart from your plan.',
  );
  await act(async () => button('Use other providers').click());
  expect(calls.providers).toHaveBeenCalledTimes(1);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[aria-label="Not now"]')!.click(),
  );
  expect(calls.dismiss).toHaveBeenCalledTimes(1);
});

it('sets a preset up and opens its sign-in in one click, and goes back on Cancel', async () => {
  let held = false;
  const calls = await mount();
  calls.setUp.mockImplementation(async () => {
    // The prompt is held before the host hears of the new providers.
    held = calls.started.mock.calls.length > 0;
  });
  await act(async () => button('Continue with Hosted').click());
  expect(held).toBe(true);
  expect(calls.setUp).toHaveBeenCalledWith({
    signIns: { hosted: hosted.oauth },
    providers: [expect.objectContaining({ id: 'hosted', credential: 'session:hosted' })],
  });
  expect(native.calls.map(([command]) => command)).toContain('sign_in_begin');
  expect(status()).toBe('Finish signing in to Hosted in your browser.');
  expect(calls.released).not.toHaveBeenCalled();
  await act(async () => button('Cancel').click());
  expect(native.calls.map(([command]) => command)).toContain('sign_in_cancel');
  expect(buttons()).toContain('Continue with Hosted');
  // Back at the choices, nothing holds the prompt open.
  expect(calls.released).toHaveBeenCalledTimes(1);
  // Settings, for one's own providers, lets it go too.
  await act(async () => button('Use other providers').click());
  expect(calls.released).toHaveBeenCalledTimes(2);
  expect(calls.providers).toHaveBeenCalledTimes(1);
});

it('says when the sign-in is done while the models load, and is done once a model is usable', async () => {
  const calls = await mount();
  await act(async () => button('Continue with Hosted').click());
  native.status = { ...native.status, pending: false, signedIn: true, ready: true };
  await act(async () => native.handlers.get('river-pilot-sign-in')?.());
  expect(status()).toBe('Signed in to Hosted. Loading its models…');
  expect(calls.released).not.toHaveBeenCalled();
  await mount({ ...calls, needed: false });
  expect(calls.released).toHaveBeenCalled();
});

it('points only errors a provider’s setup answers at it', () => {
  for (const text of [
    'No model provider is configured; add one in Settings',
    'No provider lists the model "claude-opus-5-5"; choose it as <provider>/claude-opus-5-5',
    'Sign in to Hosted in Settings to use this provider',
    'No sign-in named "hosted" is available',
  ])
    expect(setupError(text), text).toBe(true);
  for (const text of [
    'Permission denied reading the workspace',
    'Responses API error 500: upstream failed',
  ])
    expect(setupError(text), text).toBe(false);
});

it('signs in to ChatGPT with its own commands', async () => {
  const account = chatgptAccount();
  await mount({ chatgpt: account, presets: [chatgptPreset] });
  await act(async () => button('Continue with ChatGPT').click());
  expect(account.act).toHaveBeenCalledWith('begin');
});

it('says that an account is blocked, not that it waits for a sign-in', async () => {
  await mount({ blocked: [{ label: 'Hosted', appealUrl: 'https://svc.example/appeal' }] });
  expect(container.textContent).toContain('Your Hosted account is blocked.');
  expect(container.textContent).not.toContain('for a sign-in');
  expect(container.querySelector('a')?.href).toBe('https://svc.example/appeal');
});
