// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { backend } from '../src/api';
import { ProviderSetup } from '../src/SetupPrompt';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
}));

let container: HTMLDivElement;
let root: Root;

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
  vi.mocked(backend).mockImplementation(async () => ({ docs: [], skills: [], invalidSkills: [] }));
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

async function mount(
  needed: boolean,
  text = 'No model provider is configured; add one in Settings',
) {
  const thread: Thread = {
    id: crypto.randomUUID(),
    title: 'After the switch',
    cwd: '/tmp',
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
    status: 'failed',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [
      {
        id: 'error-1',
        threadId: thread.id,
        kind: 'error',
        state: 'complete',
        text,
        at: '2026-11-25T01:00:00.000Z',
      },
    ],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const open = vi.fn();
  await act(async () =>
    root.render(
      <ProviderSetup value={{ needed, open }}>
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />
      </ProviderSetup>,
    ),
  );
  return open;
}

const setupButton = () =>
  [...container.querySelectorAll<HTMLButtonElement>('.message.error button')].find(
    (button) => button.textContent === 'Set up a provider',
  );

it('points a send’s error at the setup while River Pilot has no model it can use', async () => {
  const open = await mount(true);
  expect(container.querySelector('.error-headline')?.textContent).toContain(
    'No model provider is configured',
  );
  await act(async () => setupButton()!.click());
  expect(open).toHaveBeenCalledTimes(1);
  // The click opens the setup, not the error's details.
  expect(container.querySelector<HTMLDetailsElement>('.message.error details')?.open).toBe(false);
});

it('leaves an error setup cannot answer as it is', async () => {
  await mount(true, 'Permission denied reading the workspace');
  expect(container.querySelector('.error-headline')?.textContent).toContain('Permission denied');
  expect(setupButton()).toBeUndefined();
});

it('leaves an error as it is once a model is usable', async () => {
  await mount(false);
  expect(container.querySelector('.error-headline')).not.toBeNull();
  expect(setupButton()).toBeUndefined();
});
