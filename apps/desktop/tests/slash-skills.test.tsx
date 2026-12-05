// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({
    docs: [],
    skills: [{ name: 'demo', description: 'Demo', path: '/repo/.agents/skills/demo/SKILL.md' }],
    invalidSkills: [
      {
        path: '/repo/.agents/skills/broken/SKILL.md',
        error: 'mapping values are not allowed in this context at line 2 column 40',
      },
    ],
  })),
}));

let container: HTMLDivElement;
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
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        details={{ prs: [], stats: { skillsRead: [], files: [], commands: 0 } } as never}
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
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('offers skills after / and inserts the picked one', async () => {
  const input = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    input.focus();
    setter.call(input, 'Please /');
    input.setSelectionRange(8, 8);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const options = [...container.querySelectorAll('[aria-label="Skill completions"] li')];
  expect(options.map((o) => o.querySelector('strong')!.textContent)).toContain('/demo');
  await act(async () => {
    options[0].dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
  });
  expect(input.value).toBe('Please /demo ');
  expect(fail).not.toHaveBeenCalled();
});

it('reports skills that failed to parse beside the ones that did', async () => {
  HTMLDialogElement.prototype.showModal = function () {
    this.setAttribute('open', '');
  };
  HTMLDialogElement.prototype.close = function () {
    this.removeAttribute('open');
  };
  await act(async () => container.querySelector<HTMLButtonElement>('.context-ring')!.click());
  const summary = container.querySelector('.context-skills-row .summary')!;
  expect(summary.textContent).toContain('1 skills');
  expect(summary.textContent).toContain('1 invalid');
  const link = container.querySelector<HTMLButtonElement>('.context-skills')!;
  await act(async () => link.click());
  const broken = [...container.querySelectorAll('[aria-label="Detected skills"] li.invalid')];
  expect(broken).toHaveLength(1);
  expect(broken[0].textContent).toContain('broken');
  expect(broken[0].textContent).toContain('mapping values are not allowed');
});
