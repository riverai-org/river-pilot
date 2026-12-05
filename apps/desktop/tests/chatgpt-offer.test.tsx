// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { offersChatgpt, useChatgpt } from '../src/ChatgptControls';

const native = vi.hoisted(() => ({
  calls: [] as string[],
  listeners: new Map<string, () => void>(),
  desktop: ['openai'] as string[],
  status: { signedIn: false, ready: false, pending: false } as Record<string, unknown>,
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => {
    if (command === 'vendor_sign_ins') return native.desktop;
    native.calls.push(command);
    return native.status;
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    native.calls.push(`listen ${event}`);
    native.listeners.set(event, handler);
    return () => {
      native.listeners.delete(event);
    };
  }),
}));

afterEach(() => {
  native.calls = [];
  native.listeners.clear();
  native.desktop = ['openai'];
  native.status = { signedIn: false, ready: false, pending: false };
  vi.resetModules();
});

function Probe({ offered }: { offered: boolean }) {
  useChatgpt(offered);
  return null;
}

it('knows whether the host offers ChatGPT sign-in only from its presets', () => {
  expect(offersChatgpt(undefined)).toBeUndefined();
  expect(offersChatgpt([])).toBe(false);
  expect(offersChatgpt([{ signIn: 'svc' }, {}])).toBe(false);
  expect(offersChatgpt([{ signIn: 'chatgpt' }])).toBe(true);
});

it('asks a host for its ChatGPT account only once it offers the sign-in', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  await act(async () => root.render(<Probe offered={false} />));
  expect(native.calls).toEqual([]);
  await act(async () => root.render(<Probe offered />));
  expect(native.calls).toEqual([
    'listen river-pilot-chatgpt',
    'listen river-pilot-resync',
    'chatgpt_status',
  ]);
  // A daemon reconnect (`river-pilot-resync`) re-reads account status.
  native.calls = [];
  await act(async () => native.listeners.get('river-pilot-resync')?.());
  expect(native.calls).toEqual(['chatgpt_status']);
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

/** What `useChatgptOffered` says for `presets`, on a desktop built with `desktop`. */
async function offered(desktop: string[], presets: { signIn?: string }[] | undefined) {
  native.desktop = desktop;
  // Each build of the desktop asks for its own sign-ins once.
  vi.resetModules();
  const { useChatgptOffered } = await import('../src/ChatgptControls');
  const seen: (boolean | undefined)[] = [];
  function Offer() {
    seen.push(useChatgptOffered(presets));
    return null;
  }
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const root = createRoot(document.createElement('div'));
  await act(async () => root.render(<Offer />));
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
  return seen;
}

it('offers ChatGPT only where this desktop and its host both have it, and nothing while asking', async () => {
  const chatgpt = [{ signIn: 'chatgpt' }];
  // Both have it: unknown until the desktop answers, then offered.
  expect(await offered(['openai'], chatgpt)).toEqual([undefined, true]);
  // A desktop without it, beside a host with it: never offered.
  expect((await offered([], chatgpt)).at(-1)).toBe(false);
  // A desktop with it, beside a host without it: not offered.
  expect((await offered(['openai'], [{ signIn: 'svc' }])).at(-1)).toBe(false);
  // Presets still loading: not known yet.
  expect((await offered(['openai'], undefined)).at(-1)).toBeUndefined();
});

it('serves cached desktop vendor sign-ins synchronously on later mounts', async () => {
  native.desktop = ['openai'];
  vi.resetModules();
  const { useDesktopVendorSignIns } = await import('../src/ChatgptControls');
  const first: (readonly string[] | undefined)[] = [];
  const second: (readonly string[] | undefined)[] = [];
  function Probe({ seen }: { seen: (readonly string[] | undefined)[] }) {
    seen.push(useDesktopVendorSignIns());
    return null;
  }
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const root = createRoot(document.createElement('div'));
  await act(async () => root.render(<Probe seen={first} />));
  expect(first).toEqual([undefined, ['openai']]);
  await act(async () => root.unmount());
  const next = createRoot(document.createElement('div'));
  await act(async () => next.render(<Probe seen={second} />));
  // Already resolved on the first mount: no undefined flash on remount.
  expect(second).toEqual([['openai']]);
  await act(async () => next.unmount());
  vi.unstubAllGlobals();
});

it('says a sign-in the host leaves out cannot be used, and offers no way to sign in', async () => {
  native.status = {
    signedIn: false,
    ready: false,
    pending: false,
    unavailable: 'This build of River Pilot has no Claude sign-in; remove this provider in Settings',
  };
  const { SignInControls } = await import('../src/ChatgptControls');
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  await act(async () => root.render(<SignInControls account="claude" label="Claude" />));
  expect(container.textContent).toContain('This build of River Pilot has no Claude sign-in');
  expect(container.querySelectorAll('button')).toHaveLength(0);
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

it('shows Session expired and Try again when ChatGPT requires reauthentication', async () => {
  native.status = {
    signedIn: true,
    ready: false,
    requiresReauth: true,
    canRetry: true,
    email: 'tester@example.com',
    plan: 'plus',
    pending: false,
    error: 'Your ChatGPT session could not be refreshed. Sign in to ChatGPT again.',
  };
  const { ChatgptControls, useChatgpt } = await import('../src/ChatgptControls');
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function View() {
    return <ChatgptControls account={useChatgpt(true)} />;
  }
  const container = document.createElement('div');
  const root = createRoot(container);
  await act(async () => root.render(<View />));
  expect(container.textContent).toContain('tester@example.com · plus · Session expired');
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Your ChatGPT session expired. Try again or sign in again.',
  );
  const retry = [...container.querySelectorAll('button')].find(
    (b) => b.textContent === 'Try again',
  );
  expect(retry).toBeDefined();
  native.calls = [];
  native.status = {
    signedIn: true,
    ready: true,
    requiresReauth: false,
    canRetry: true,
    email: 'tester@example.com',
    plan: 'plus',
    pending: false,
    error: null,
  };
  await act(async () => retry!.click());
  expect(native.calls).toEqual(['chatgpt_retry', 'chatgpt_status']);
  expect(container.textContent).toContain('tester@example.com · plus · Account ready');
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

it('hides Try again when connected to an older daemon whose status omits canRetry', async () => {
  native.status = {
    signedIn: true,
    ready: false,
    requiresReauth: true,
    email: 'tester@example.com',
    plan: 'plus',
    pending: false,
    error: 'Your ChatGPT session could not be refreshed. Sign in to ChatGPT again.',
  };
  const { ChatgptControls, useChatgpt } = await import('../src/ChatgptControls');
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  function View() {
    return <ChatgptControls account={useChatgpt(true)} />;
  }
  const container = document.createElement('div');
  const root = createRoot(container);
  await act(async () => root.render(<View />));
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Your ChatGPT session expired. Sign in again.',
  );
  expect(
    [...container.querySelectorAll('button')].map((b) => b.textContent),
  ).not.toContain('Try again');
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});
