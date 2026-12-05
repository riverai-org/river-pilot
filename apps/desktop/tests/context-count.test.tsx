// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread, type ThreadDetails } from '../src/types';

const SKILL = '/repo/.agents/skills/demo/SKILL.md';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({
    docs: [
      { path: '/home/ada/.config/river-pilot/AGENTS.md', bytes: 2048 },
      { path: '/repo/AGENTS.md', bytes: 1024 },
    ],
    skills: [
      { name: 'demo', description: 'Demo', path: SKILL },
      { name: 'other', description: 'Other', path: '/repo/.agents/skills/other/SKILL.md' },
    ],
    invalidSkills: [],
  })),
}));

let container: HTMLDivElement;
let render: (skillsRead: string[]) => Promise<void>;
let root: Root;
const fail = vi.fn();

const thread: Thread = {
  id: 'thread',
  title: 'Thread',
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
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};

beforeEach(async () => {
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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  render = (skillsRead) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          details={
            { prs: [], stats: { skillsRead, files: [], commands: 0 } } as unknown as ThreadDetails
          }
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
  await render([]);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('counts the always-on instruction files as loaded, then each skill the thread reads', async () => {
  await act(async () => container.querySelector<HTMLButtonElement>('.context-ring')!.click());
  const status = () => container.querySelector('.context-skills-row .summary')!.textContent;
  expect(status()).toBe('2 skills · 2 loaded');
  await render([SKILL]);
  expect(status()).toBe('2 skills · 3 loaded');
});
