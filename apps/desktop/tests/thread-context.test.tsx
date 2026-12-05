// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { LinkError } from '../src/linkError';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', async () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(),
  isLinkError: (await import('../src/linkError')).isLinkError,
}));

const context = {
  docs: [],
  skills: [{ name: 'demo', description: 'Demo', path: '/repo/.agents/skills/demo/SKILL.md' }],
  invalidSkills: [],
};

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

const base: Thread = {
  id: 'thread',
  title: 'New thread',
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
  untitled: true,
  queuePaused: false,
  warp: null,
};

const transcripts = createTranscriptCache(async () => ({
  threadId: base.id,
  items: [],
  before: null,
}));

const render = (thread: Thread) =>
  act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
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

async function slashOptions(text = '/') {
  const input = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    input.focus();
    setter.call(input, text);
    input.setSelectionRange(text.length, text.length);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
    (option) => option.textContent,
  );
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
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
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/** The thread's context reads, apart from the model list the composer's chip loads. */
const contextCalls = () => vi.mocked(backend).mock.calls.filter(([method]) => method === 'context');

it("asks the thread's host for its skills again after the link drops", async () => {
  vi.mocked(backend)
    .mockRejectedValueOnce(new LinkError('peer did not answer within 30s'))
    .mockResolvedValue(context);
  await render(base);
  expect(await slashOptions()).toEqual([]);
  await act(async () => vi.advanceTimersByTimeAsync(1_000));
  expect(await slashOptions('/d')).toEqual(['/demo']);
  expect(contextCalls()).toEqual([
    ['context', { threadId: 'thread' }],
    ['context', { threadId: 'thread' }],
  ]);
  expect(fail).not.toHaveBeenCalled();
});

it('shows the link error once the retries run out', async () => {
  vi.mocked(backend).mockRejectedValue(new LinkError('peer is offline'));
  await render(base);
  await act(async () => vi.advanceTimersByTimeAsync(10 * 60_000));
  expect(contextCalls()).toHaveLength(7);
  expect(fail).toHaveBeenCalledTimes(1);
  expect(String(fail.mock.calls[0][0])).toMatch(/skills.*peer is offline/);
});

it('reports a refusal from the host instead of retrying it', async () => {
  vi.mocked(backend).mockRejectedValue(new Error('no such thread'));
  await render(base);
  await act(async () => vi.advanceTimersByTimeAsync(60_000));
  expect(contextCalls()).toHaveLength(1);
  expect(fail).toHaveBeenCalledTimes(1);
});

it('reads the skills again once the workspace setup settles', async () => {
  vi.mocked(backend)
    .mockResolvedValueOnce({ docs: [], skills: [], invalidSkills: [] })
    .mockResolvedValue(context);
  await render({ ...base, setup: { state: 'preparing', detail: 'Creating worktree' } });
  expect(await slashOptions()).toEqual([]);
  await render(base);
  expect(await slashOptions('/d')).toEqual(['/demo']);
});

it("keeps the context ring, with the owner's last reading, through replica replies", async () => {
  vi.mocked(backend).mockResolvedValue(context);
  const usage = (used: number) => ({ used, window: 200_000, estimated: false });
  const show = (ownerOffline: boolean, stats: object) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={base}
          details={{ prs: [], ownerOffline, stats: { files: [], commands: 0, ...stats } } as never}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => base)}
          fail={fail}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
  await show(false, { skillsRead: [], usage: usage(50_000) });
  const ring = container.querySelector('.context-ring')!;
  expect(ring.getAttribute('title')).toMatch(/^25% /);
  expect(ring.classList.contains('stale')).toBe(false);
  await show(true, { skillsRead: [] });
  expect(container.querySelector('.context-ring')).toBe(ring);
  expect(ring.getAttribute('title')).toMatch(/^25% .*the owner is offline/);
  expect(ring.classList.contains('stale')).toBe(true);
  await show(false, { skillsRead: [], usage: usage(100_000) });
  expect(container.querySelector('.context-ring')).toBe(ring);
  expect(ring.getAttribute('title')).toMatch(/^50% .*last provider response/);
  expect(ring.classList.contains('stale')).toBe(false);
});

it('says the owner is offline, with no count, when the hub answers from its replica', async () => {
  vi.mocked(backend).mockResolvedValue(context);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={base}
        details={
          {
            prs: [],
            stats: { skillsRead: [], files: [], commands: 0 },
            ownerOffline: true,
          } as never
        }
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => base)}
        fail={fail}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
  await act(async () => container.querySelector<HTMLButtonElement>('.context-ring')!.click());
  expect(container.querySelector('.context-skills-row .summary')!.textContent).toBe(
    'owner offline',
  );
});
