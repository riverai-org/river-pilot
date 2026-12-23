// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import {
  COMPLETER_PAGE_SIZE,
  completerPageStep,
  matchSkills,
  skillCountLabel,
} from '../src/skillCompletions';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Skill, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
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

async function renderWithSkills(skills: Skill[]) {
  vi.mocked(backend).mockResolvedValueOnce({
    docs: [],
    skills,
    invalidSkills: [],
  });
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  const customThread: Thread = { ...thread, id: `thread-${Math.random()}` };
  await act(async () =>
    root.render(
      <ThreadChat
        thread={customThread}
        details={{ prs: [], stats: { skillsRead: [], files: [], commands: 0 } } as never}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => customThread)}
        fail={fail}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
  return container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
}

async function typeDraft(input: HTMLTextAreaElement, text: string, caret = text.length) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    input.focus();
    setter.call(input, text);
    input.setSelectionRange(caret, caret);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function pressKey(input: HTMLTextAreaElement, key: string, init: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  await act(async () => {
    input.dispatchEvent(event);
  });
  return event;
}

const manySkills: Skill[] = [
  { name: 'alpha', path: '/skills/alpha', description: 'First utility' },
  { name: 'beta', path: '/skills/beta', description: 'Second utility' },
  { name: 'compact', path: '/skills/compact', description: 'Compact thread context' },
  { name: 'deploy', path: '/skills/deploy', description: 'Deploy service release' },
  { name: 'echo', path: '/skills/echo', description: 'Echo diagnostics' },
  { name: 'format', path: '/skills/format', description: 'Format repository files' },
  { name: 'github-actions', path: '/skills/github-actions', description: 'Maintain CI workflows' },
  { name: 'janitor', path: '/skills/janitor', description: 'Remove stale worktrees cleanly' },
  { name: 'my-git-helper', path: '/skills/my-git-helper', description: 'Helper for branches' },
  { name: 'oversleep', path: '/skills/oversleep', description: 'Mid-word sleep match' },
  { name: 'plan', path: '/skills/plan', description: 'Draft an implementation plan' },
  { name: 'plan-review', path: '/skills/plan-review', description: 'Review plans before coding' },
  { name: 'resume', path: '/skills/resume', description: 'Résumé builder for outlines' },
  { name: 'ship', path: '/skills/ship', description: 'Open and merge pull requests' },
  {
    name: 'thread-sleep',
    path: '/skills/thread-sleep',
    description: 'Put thread to sleep until a deadline',
  },
  {
    name: 'warp-captain',
    path: '/skills/warp-captain',
    description: 'Coordinate a warp and plan tasks',
  },
];

it('lists all skills beyond 8 with a count and supports PageDown/PageUp navigation with scrollIntoView', async () => {
  const scrolled: string[] = [];
  const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
    scrolled.push(this.querySelector('strong')?.textContent ?? '');
  };
  try {
    const input = await renderWithSkills(manySkills);
    await typeDraft(input, '/');
    const options = [...container.querySelectorAll('[aria-label="Skill completions"] li')];
    expect(options).toHaveLength(manySkills.length);
    expect(container.querySelector('.completer-status')?.textContent).toBe(
      `${manySkills.length} skills`,
    );

    // PageDown jumps down past the 8th item and scrolls the active item into view.
    const down = await pressKey(input, 'PageDown');
    expect(down.defaultPrevented).toBe(true);
    const afterPageDown = container.querySelector(
      '[aria-label="Skill completions"] li[aria-selected="true"] strong',
    )?.textContent;
    expect(afterPageDown).toBe('/my-git-helper');
    expect(scrolled).toContain('/my-git-helper');

    // Another PageDown clamps to the last skill.
    await pressKey(input, 'PageDown');
    expect(
      container.querySelector('[aria-label="Skill completions"] li[aria-selected="true"] strong')
        ?.textContent,
    ).toBe('/warp-captain');

    // PageUp moves back up and clamps to the first skill when repeated.
    await pressKey(input, 'PageUp');
    expect(
      container.querySelector('[aria-label="Skill completions"] li[aria-selected="true"] strong')
        ?.textContent,
    ).toBe('/janitor');
    await pressKey(input, 'PageUp');
    expect(
      container.querySelector('[aria-label="Skill completions"] li[aria-selected="true"] strong')
        ?.textContent,
    ).toBe('/alpha');

    // ArrowDown and Enter inserts a skill past the old 8-item cap.
    await pressKey(input, 'PageDown');
    await pressKey(input, 'ArrowDown');
    await pressKey(input, 'Enter');
    expect(input.value).toBe('/oversleep ');
  } finally {
    HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
  }
});

it('matches skills case-insensitively across name prefixes, word segments, substrings, and descriptions', async () => {
  const input = await renderWithSkills(manySkills);

  // Mixed-case query ranks exact name, then name prefix, then description match.
  await typeDraft(input, '/Plan');
  expect(
    [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
      (node) => node.textContent,
    ),
  ).toEqual(['/plan', '/plan-review', '/warp-captain']);
  expect(container.querySelector('.completer-status')?.textContent).toBe(
    `3 of ${manySkills.length} skills`,
  );

  // Hyphen word-segment prefix ranks ahead of mid-word substring.
  await typeDraft(input, '/sleep');
  expect(
    [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
      (node) => node.textContent,
    ),
  ).toEqual(['/thread-sleep', '/oversleep']);

  // Description-only query finds the matching skill.
  await typeDraft(input, '/worktree');
  expect(
    [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
      (node) => node.textContent,
    ),
  ).toEqual(['/janitor']);
  expect(container.querySelector('.completer-status')?.textContent).toBe(
    `1 of ${manySkills.length} skills`,
  );

  // Accented queries (both NFC and NFD) reach the matcher from the composer and insert cleanly.
  await typeDraft(input, '/résumé');
  expect(
    [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
      (node) => node.textContent,
    ),
  ).toEqual(['/resume']);
  await pressKey(input, 'Enter');
  expect(input.value).toBe('/resume ');

  await typeDraft(input, '/re\u0301sume\u0301');
  expect(
    [...container.querySelectorAll('[aria-label="Skill completions"] li strong')].map(
      (node) => node.textContent,
    ),
  ).toEqual(['/resume']);
  await pressKey(input, 'Enter');
  expect(input.value).toBe('/resume ');
});

it('keeps the slash menu open while dragging its scrollbar and closes on outside blur', async () => {
  const input = await renderWithSkills(manySkills);
  await typeDraft(input, '/');
  const list = container.querySelector<HTMLElement>('.slash-completer-list');
  expect(list).not.toBeNull();

  // Mousedown on the scrollable list (e.g. scrollbar thumb) does not dismiss on blur.
  await act(async () => {
    list!.dispatchEvent(
      new MouseEvent('mousedown', { button: 0, bubbles: true, cancelable: true }),
    );
    input.blur();
  });
  expect(document.activeElement).not.toBe(input);
  expect(container.querySelector('.slash-completer')).not.toBeNull();

  // Releasing the mouse returns focus cleanly; a subsequent outside blur closes the popup.
  await act(async () => {
    window.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
  });
  expect(document.activeElement).toBe(input);

  await act(async () => {
    input.blur();
  });
  expect(container.querySelector('.slash-completer')).toBeNull();
});

it('recovers when a native scrollbar swallows mouseup, on outside click or mousemove, and ignores right-click', async () => {
  const input = await renderWithSkills(manySkills);
  const outside = document.createElement('button');
  outside.type = 'button';
  outside.textContent = 'Outside';
  container.append(outside);

  // Swallowed mouseup followed by mousemove with buttons: 0 restores focus to the composer.
  await typeDraft(input, '/');
  const list1 = container.querySelector<HTMLElement>('.slash-completer-list')!;
  await act(async () => {
    list1.dispatchEvent(
      new MouseEvent('mousedown', { button: 0, bubbles: true, cancelable: true }),
    );
    input.blur();
  });
  expect(document.activeElement).not.toBe(input);
  expect(container.querySelector('.slash-completer')).not.toBeNull();
  await act(async () => {
    window.dispatchEvent(new MouseEvent('mousemove', { buttons: 0, bubbles: true }));
  });
  expect(document.activeElement).toBe(input);
  expect(container.querySelector('.slash-completer')).not.toBeNull();

  // Swallowed mouseup followed by clicking outside dismisses the popup without stealing focus back.
  await act(async () => {
    list1.dispatchEvent(
      new MouseEvent('mousedown', { button: 0, bubbles: true, cancelable: true }),
    );
    input.blur();
  });
  await act(async () => {
    outside.dispatchEvent(
      new MouseEvent('mousedown', { button: 0, bubbles: true, cancelable: true }),
    );
    outside.focus();
    outside.dispatchEvent(new MouseEvent('mouseup', { button: 0, bubbles: true }));
  });
  expect(container.querySelector('.slash-completer')).toBeNull();
  expect(document.activeElement).toBe(outside);

  // Secondary button mousedown on the scrollable list does not arm the pointer guard.
  await typeDraft(input, '/p');
  const list2 = container.querySelector<HTMLElement>('.slash-completer-list')!;
  await act(async () => {
    list2.dispatchEvent(
      new MouseEvent('mousedown', { button: 2, bubbles: true, cancelable: true }),
    );
    input.blur();
  });
  expect(container.querySelector('.slash-completer')).toBeNull();
});

it('keeps the slash menu open when clicking the status header and wraps ArrowUp to the last skill', async () => {
  const input = await renderWithSkills(manySkills);
  await typeDraft(input, '/');
  const status = container.querySelector<HTMLElement>('.completer-status');
  expect(status).not.toBeNull();
  expect(status!.getAttribute('aria-hidden')).toBe('true');

  const mousedown = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
  await act(async () => {
    status!.dispatchEvent(mousedown);
  });
  expect(mousedown.defaultPrevented).toBe(true);
  expect(container.querySelector('.slash-completer')).not.toBeNull();

  await pressKey(input, 'ArrowUp');
  expect(
    container.querySelector('[aria-label="Skill completions"] li[aria-selected="true"] strong')
      ?.textContent,
  ).toBe('/warp-captain');
});

it('ranks skill matches across all tiers, folds accents, and formats counts and page steps', () => {
  const catalog: Skill[] = [
    { name: 'desc-sub', path: '/s/1', description: 'handles preplanning notes' },
    { name: 'desc-word', path: '/s/2', description: 'helps plan migrations' },
    { name: 'myplan', path: '/s/3', description: 'generic helper' },
    { name: 'z-plan', path: '/s/4', description: 'generic helper' },
    { name: 'a-plan', path: '/s/5', description: 'generic helper' },
    { name: 'planner', path: '/s/6', description: 'generic helper' },
    { name: 'plan', path: '/s/7', description: 'generic helper' },
    { name: 'resume', path: '/s/8', description: 'Résumé builder' },
    { name: 'autopilot-w', path: '/s/9', description: 'mid-word pilot-w match' },
    { name: 'river-pilot-warps', path: '/s/10', description: 'word-boundary pilot-w match' },
  ];

  expect(matchSkills(catalog, '').map((s) => s.name)).toEqual(catalog.map((s) => s.name));
  expect(matchSkills(catalog, 'PLAN').map((s) => s.name)).toEqual([
    'plan',
    'planner',
    'a-plan',
    'z-plan',
    'myplan',
    'desc-word',
    'desc-sub',
  ]);
  expect(matchSkills(catalog, 'pilot-w').map((s) => s.name)).toEqual([
    'river-pilot-warps',
    'autopilot-w',
  ]);
  expect(matchSkills(catalog, 'resume').map((s) => s.name)).toEqual(['resume']);
  expect(matchSkills(catalog, 'résumé').map((s) => s.name)).toEqual(['resume']);
  expect(matchSkills(catalog, 'zzz')).toEqual([]);

  expect(skillCountLabel(1, 1, '')).toBe('1 skill');
  expect(skillCountLabel(15, 15, '')).toBe('15 skills');
  expect(skillCountLabel(1, 1, 'a')).toBe('1 of 1 skill');
  expect(skillCountLabel(3, 15, 'plan')).toBe('3 of 15 skills');

  expect(completerPageStep(null)).toBe(COMPLETER_PAGE_SIZE);
  const fakeList = document.createElement('ul');
  const fakeRow = document.createElement('li');
  fakeRow.setAttribute('role', 'option');
  Object.defineProperty(fakeList, 'clientHeight', { value: 220 });
  Object.defineProperty(fakeRow, 'offsetHeight', { value: 40 });
  fakeList.append(fakeRow);
  expect(completerPageStep(fakeList)).toBe(5);
});
