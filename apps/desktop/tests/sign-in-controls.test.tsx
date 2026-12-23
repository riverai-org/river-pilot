// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SignInControls, type ChatgptStatus } from '../src/ChatgptControls';

const PAGE = 'https://auth.example/oauth/code/callback?state=s';

const native = vi.hoisted(() => ({
  status: null as unknown as ChatgptStatus,
  calls: [] as [string, Record<string, unknown> | undefined][],
  finishFails: false,
  opened: [] as string[],
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    native.calls.push([command, args]);
    if (command === 'sign_in_status') return { ...native.status };
    if (command === 'sign_in_code_begin') {
      Object.assign(native.status, { pending: true, awaitingCode: true });
      return PAGE;
    }
    if (command === 'sign_in_code_finish') {
      if (native.finishFails) throw new Error('That code is from another sign-in.');
      Object.assign(native.status, {
        pending: false,
        awaitingCode: false,
        signedIn: true,
        ready: true,
      });
      return null;
    }
    if (command === 'sign_in_cancel') {
      Object.assign(native.status, { pending: false, awaitingCode: false });
      return null;
    }
    throw new Error(`unexpected command ${command}`);
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn(async (url: string) => {
    native.opened.push(url);
  }),
}));

let container: HTMLDivElement;
let root: Root;

const settle = () =>
  act(async () => {
    for (let i = 0; i < 5; i++) await new Promise((resolve) => setTimeout(resolve, 0));
  });

async function render() {
  await act(async () => root.render(<SignInControls account="claude" label="Claude" />));
  await settle();
}

const buttons = () => [...container.querySelectorAll('button')].map((b) => b.textContent);
const button = (text: string) => {
  const found = [...container.querySelectorAll('button')].find((b) => b.textContent === text);
  if (!found) throw new Error(`no button ${text}: ${buttons().join(', ')}`);
  return found;
};
const click = async (text: string) => {
  await act(async () => button(text).click());
  await settle();
};
const codeInput = () =>
  container.querySelector<HTMLInputElement>('input[aria-label="Claude sign-in code"]');
const type = async (value: string) => {
  const input = codeInput()!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
};
const commands = (name: string) => native.calls.filter(([command]) => command === name);

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  native.status = {
    signedIn: false,
    ready: false,
    requiresReauth: false,
    email: null,
    plan: null,
    pending: false,
    error: null,
    codeSignIn: true,
    awaitingCode: false,
  };
  native.calls = [];
  native.finishFails = false;
  native.opened = [];
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

it('signs in with the code the sign-in page shows', async () => {
  await render();
  expect(buttons()).toEqual(['Sign in to Claude', 'Sign in with a code']);
  await click('Sign in with a code');
  expect(native.opened).toEqual([PAGE]);
  expect(container.textContent).toContain('paste the code it shows');
  expect(container.textContent).toContain(PAGE);
  expect(button('Finish sign-in').disabled).toBe(true);
  await type('  the-code#s ');
  await click('Finish sign-in');
  expect(commands('sign_in_code_finish')).toEqual([
    ['sign_in_code_finish', { account: 'claude', code: 'the-code#s' }],
  ]);
  expect(codeInput()).toBeNull();
  expect(container.textContent).toContain('Account ready');
});

it('keeps the code box, with why, when a code is refused', async () => {
  native.finishFails = true;
  await render();
  await click('Sign in with a code');
  await type('stale#other');
  await click('Finish sign-in');
  expect(codeInput()?.value).toBe('stale#other');
  expect(container.textContent).toContain('another sign-in');
  await click('Cancel sign-in');
  expect(commands('sign_in_cancel')).toHaveLength(1);
  expect(codeInput()).toBeNull();
});

it('offers no code sign-in where the server shows no code', async () => {
  native.status.codeSignIn = false;
  await render();
  expect(buttons()).toEqual(['Sign in to Claude']);
});

it('says a blocked account is blocked and links the appeal, not that its session expired', async () => {
  const appealUrl = 'https://svc.example/appeal';
  native.status = {
    ...native.status,
    signedIn: true,
    requiresReauth: true,
    appealUrl,
    error: `Your Claude account is blocked. Submit an appeal: ${appealUrl}`,
  };
  await render();
  expect(container.textContent).toContain('Account blocked');
  expect(container.textContent).not.toContain('expired');
  const alert = container.querySelector('[role="alert"]')!;
  expect(alert.textContent).toBe(
    'Your Claude account is blocked. If you think this is a mistake, submit an appeal.',
  );
  const link = alert.querySelector('a')!;
  expect(link.href).toBe(appealUrl);
  await act(async () => link.click());
  expect(native.opened).toEqual([appealUrl]);
  // Another account, or this one once it is unblocked, can still sign in.
  expect(buttons()).toContain('Sign in again');
});

it('shows why a new sign-in failed beside the block, and neither while one is under way', async () => {
  const blocked = {
    ...native.status,
    signedIn: true,
    requiresReauth: true,
    appealUrl: 'https://svc.example/appeal',
    attemptError: 'Timed out waiting for the Claude sign-in.',
    error: 'Timed out waiting for the Claude sign-in.',
  };
  native.status = blocked;
  await render();
  const alerts = () =>
    [...container.querySelectorAll('[role="alert"]')].map((alert) => alert.textContent);
  expect(alerts()).toEqual([
    'Your Claude account is blocked. If you think this is a mistake, submit an appeal.',
    'Couldn’t update your account. Try again.',
  ]);
  expect(container.textContent).toContain('Timed out waiting for the Claude sign-in.');
  act(() => root.unmount());
  root = createRoot(container);
  native.status = {
    ...blocked,
    pending: true,
    attemptError: undefined,
    error: 'Your Claude account is blocked.',
  };
  await render();
  expect(alerts()).toEqual([]);
  expect(container.textContent).not.toContain('expired');
});
