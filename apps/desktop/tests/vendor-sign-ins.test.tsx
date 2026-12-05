// @vitest-environment jsdom
// A desktop built without vendor sign-ins (`RIVER_PILOT_PROVIDER_SIGNIN`) beside a
// host built with them: it offers neither ChatGPT's nor Claude's sign-in,
// says so for a provider that uses one, and keeps a sign-in of one's own.
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { vendorOf } from '../src/ChatgptControls';
import { Settings } from '../src/Settings';
import { defaultConfig, type ProviderConfig, type SignInConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
// This desktop has no vendor sign-in's commands.
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => {
    if (command === 'vendor_sign_ins') return [];
    if (command === 'sign_in_status') return { signedIn: false, ready: false, pending: false };
    throw new Error(`no host for ${command}`);
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/RemoteControlSettings', () => ({ RemoteControlSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

const updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
} as Updates;

// Claude's sign-in, as a build with it describes it, and one of the user's own.
const claude: SignInConfig = {
  name: 'Claude',
  issuer: 'https://claude.ai',
  clientId: 'vendor-client',
  endpoints: {
    authorization: 'https://claude.ai/oauth/authorize',
    token: 'https://platform.claude.com/v1/oauth/token',
  },
};
const own: SignInConfig = { name: 'Svc', issuer: 'https://auth.example/svc', clientId: 'river-pilot' };

const provider = (id: string, preset: string, account: string): ProviderConfig => ({
  id,
  name: id,
  preset,
  api: 'messages',
  baseUrl: `https://${id}.example/v1`,
  credential: `session:${account}`,
});

const preset = (id: string, signIn: string, oauth?: SignInConfig) => ({
  id,
  name: id,
  description: `${id}, signed in.`,
  connect: 'sign-in',
  signIn,
  oauth,
  default: false,
  order: 10,
  providers: [provider(id, id, signIn)],
});

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(action).mockResolvedValue(undefined);
  // The host has both vendor sign-ins.
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'provider_presets'
      ? [
          preset('chatgpt', 'chatgpt'),
          preset('claude', 'claude', claude),
          preset('svc', 'svc', own),
        ]
      : { models: [], errors: [], sounds: [] },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () =>
    root.render(
      <Settings
        config={{
          ...defaultConfig,
          providers: [
            provider('chatgpt', 'chatgpt', 'chatgpt'),
            provider('claude', 'claude', 'claude'),
            // A second Claude account, under a name of its own.
            provider('claude-2', 'claude', 'claude-1a2b3c4d'),
            provider('svc', 'svc', 'svc'),
          ],
          signIns: { claude, 'claude-1a2b3c4d': { ...claude, name: 'Claude 2' }, svc: own },
        }}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section="general"
        close={vi.fn()}
        fail={vi.fn()}
      />,
    ),
  );
  await act(async () =>
    [...container.querySelectorAll('button')].find((b) => b.textContent === 'Providers')!.click(),
  );
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const buttons = () => [...container.querySelectorAll('button')].map((b) => b.textContent);

it('offers no vendor sign-in the desktop leaves out, though its host offers it', async () => {
  const click = (element: HTMLElement) => act(async () => element.click());
  await click(
    [...container.querySelectorAll('button')].find((b) => b.textContent === 'Add provider')!,
  );
  const options = [
    ...container.querySelectorAll('dialog.add-provider [role="option"] .add-provider-option-name'),
  ].map((option) => option.firstChild!.textContent);
  expect(options).toEqual(['svc']);
  await click(container.querySelector<HTMLElement>('dialog.add-provider [aria-label="Close"]')!);
  const statuses = [...container.querySelectorAll('[data-provider]')].map((row) => [
    row.getAttribute('data-provider'),
    row.querySelector('.provider-status')!.textContent,
  ]);
  expect(statuses.slice(0, 3)).toEqual([
    ['chatgpt', 'This build of River Pilot can’t sign in to it'],
    ['claude', 'This build of River Pilot can’t sign in to it'],
    ['claude-2', 'This build of River Pilot can’t sign in to it'],
  ]);
  const open = async (id: string) => {
    await click(container.querySelector<HTMLElement>(`[data-provider="${id}"] .provider-summary`)!);
    return container.querySelector(`[data-provider="${id}"]`)!.textContent;
  };
  expect(await open('chatgpt')).toContain(
    'This build of River Pilot has no ChatGPT sign-in. Remove this provider.',
  );
  expect(buttons()).not.toContain('Sign in with ChatGPT');
  expect(await open('claude')).toContain(
    'This build of River Pilot has no Claude sign-in. Remove this provider.',
  );
  expect(buttons()).not.toContain('Sign in to Claude');
  expect(await open('claude-2')).toContain('This build of River Pilot has no Claude sign-in.');
  expect(buttons()).not.toContain('Sign in to Claude 2');
  // A sign-in of one's own is untouched.
  await open('svc');
  expect(buttons()).toContain('Sign in to Svc');
});

it('knows a vendor sign-in by where it signs in, under any name', () => {
  expect(vendorOf(claude)?.id).toBe('anthropic');
  expect(vendorOf({ ...claude, name: 'Mine', issuer: 'https://auth.example' })?.id).toBe(
    'anthropic',
  );
  expect(vendorOf({ ...own, issuer: 'https://auth.openai.com' })?.id).toBe('openai');
  for (const issuer of [
    'https://auth.example',
    'https://notclaude.ai',
    'https://claude.ai.example.com',
  ])
    expect(vendorOf({ ...own, issuer })).toBeUndefined();
  expect(vendorOf(undefined)).toBeUndefined();
});
