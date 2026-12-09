// @vitest-environment jsdom
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { answerFind, type FindRequest } from '../src/findInChat';
import { deliverFrameKey, type FrameKey } from '../src/frameKeys';
import { parseMarkdownTree } from '../src/markdownTree';
import { deliverPagePreview } from '../src/pagePreview';
import { resetPlanStoreForTest } from '../src/planStore';
import {
  defaultConfig,
  type Artifact,
  type Config,
  type Item,
  type Thread,
  type ThreadDiff,
} from '../src/types';
import { paneStart, type PanePlacement } from '../src/workspacePane';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const listening = native.listeners.get(name) ?? new Set();
    native.listeners.set(name, listening.add(callback));
    return () => listening.delete(callback);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(() => new Promise(() => {})),
  confirm: vi.fn(() => new Promise(() => {})),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: () => undefined,
  parseDocumentMarkdown: vi.fn(async (text: string, active: () => boolean) => {
    if (!active()) return;
    return parseMarkdownTree(text);
  }),
}));

const THREAD_ID = 'thread-side-find';
const MD_BRIEF_ID = 'brief-md';
const HTML_BRIEF_ID = 'brief-html';
const OUTLINE_PLAN_ID = 'plan-outline-find';

const MD_BRIEF: Artifact = {
  id: MD_BRIEF_ID,
  threadId: THREAD_ID,
  kind: 'brief',
  title: 'Markdown brief',
  summary: 'Markdown summary',
  text: '# Report\n\nAlpha Quartz one, alpha quartz two, final Quartz three.',
  revision: 1,
  state: 'active',
  at: '2026-12-07T09:00:00Z',
};

const HTML_BRIEF: Artifact = {
  id: HTML_BRIEF_ID,
  threadId: THREAD_ID,
  kind: 'brief',
  title: 'Rich HTML brief',
  summary: 'HTML summary',
  text: '# Rich HTML fallback',
  html: `<!doctype html><html><head><style>:root{--acc-bdr:#333}</style></head><body>
    <h1>Telemetry</h1>
    <p>First Garnet reading.</p>
    <p>Second garnet reading.</p>
    <details><summary>More</summary><p>Third Garnet reading.</p></details>
  </body></html>`,
  revision: 1,
  state: 'active',
  at: '2026-12-07T10:00:00Z',
};

const OUTLINE_PLAN: Artifact = {
  id: OUTLINE_PLAN_ID,
  threadId: THREAD_ID,
  kind: 'plan',
  title: 'Outline Find Plan',
  summary: 'Plan summary',
  text: [
    '# Plan Overview',
    '',
    'First topaz paragraph.',
    '',
    '## Architecture',
    '',
    'Second topaz paragraph.',
    '',
    '## Rollout',
    '',
    'Third topaz paragraph.',
  ].join('\n'),
  revision: 1,
  state: 'active',
  at: '2026-12-07T11:00:00Z',
  todos: [],
};

const ARTIFACTS: Record<string, Artifact> = {
  [MD_BRIEF_ID]: MD_BRIEF,
  [HTML_BRIEF_ID]: HTML_BRIEF,
  [OUTLINE_PLAN_ID]: OUTLINE_PLAN,
};

const THREAD_DIFF: ThreadDiff = {
  state: 'ready',
  base: { name: 'main', oid: 'abc1234' },
  truncated: false,
  files: [
    {
      path: 'src/search.ts',
      status: 'modified',
      content: 'text',
      added: 2,
      removed: 0,
      hunks: [
        {
          oldStart: 1,
          oldLines: 1,
          newStart: 1,
          newLines: 3,
          lines: [' const a = 1;', '+const opalNeedle = "found";', '+export { opalNeedle };'],
        },
      ],
    },
  ],
};

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  isLinkError: () => false,
  workflow: vi.fn(async (_threadId: string, method: string, input?: Record<string, unknown>) => {
    if (method === 'plans') return { plans: Object.values(ARTIFACTS) };
    if (method === 'plan') {
      const id = String(input?.id ?? '');
      return ARTIFACTS[id] ?? null;
    }
    if (method === 'thread_diff') return THREAD_DIFF;
    if (method === 'details') return { workspaces: [], documents: [], milestones: [], prs: [] };
    if (['projects', 'worktrees', 'import_candidates'].includes(method)) return [];
    if (method === 'prs') return { prs: [] };
    return {};
  }),
  backend: vi.fn(async (method: string) =>
    method === 'attach'
      ? {
          state: 'connected',
          daemon: { capabilities: ['thread_diff', 'rich_html_briefs'] },
        }
      : method === 'hosts'
        ? {}
        : method === 'daily_moments'
          ? []
          : method === 'prs'
            ? { prs: [] }
            : { docs: [], skills: [], invalidSkills: [] },
  ),
}));

vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgptOffered: () => false,
  useDesktopVendorSignIns: () => ({ offerings: [], status: {} }),
  useChatgpt: () => ({
    status: { signedIn: false, ready: false },
    phase: null,
    error: '',
    act: vi.fn(),
  }),
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

class InlineFindWorker {
  onmessage?: (event: { data: unknown }) => void;
  texts: ReadonlyMap<number, string> = new Map();
  terminated = false;
  postMessage(data: FindRequest) {
    const answer = answerFind(data, this.texts);
    this.texts = answer.held;
    const result = { id: data.id, found: answer.found };
    queueMicrotask(() => {
      if (!this.terminated) this.onmessage?.({ data: result });
    });
  }
  terminate() {
    this.terminated = true;
  }
}

const config: Config = {
  ...defaultConfig,
  defaultWorkspace: '/tmp/project',
};

const thread: Thread = {
  id: THREAD_ID,
  title: 'Side find thread',
  cwd: '/tmp/project',
  model: 'claude-sonnet-4-5',
  effort: 'medium',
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
  lastUsedAt: '2026-12-07T12:00:00Z',
};

const transcript: Item[] = [
  {
    id: 'msg-1',
    threadId: THREAD_ID,
    seq: 1,
    kind: 'user',
    text: 'Check cobalt in chat.',
    at: '2026-12-07T08:00:00Z',
    state: 'complete',
  },
];

let container: HTMLDivElement;
let root: Root;
let nextSession = 1;

const settle = () => act(async () => void (await new Promise((done) => setTimeout(done, 40))));

function pressCmdF() {
  const target = document.activeElement ?? document.body;
  target.dispatchEvent(
    new KeyboardEvent('keydown', {
      key: 'f',
      code: 'KeyF',
      metaKey: true,
      bubbles: true,
      cancelable: true,
    }),
  );
}

async function typeFindQuery(input: HTMLInputElement, value: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  await act(async () => {
    set.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function sessionOf(frame: HTMLIFrameElement): string {
  const match = /^river-pilot-page:\/\/([^/]+)\//.exec(frame.getAttribute('src') ?? '');
  if (!match) throw new Error(`No river-pilot-page session in ${frame.getAttribute('src')}`);
  return match[1];
}

async function mountApp({
  placement = 'beside',
  platform = 'MacIntel',
  tabs,
  active,
  onWatchDocument,
}: {
  placement?: PanePlacement;
  platform?: string;
  tabs: Array<Record<string, unknown>>;
  active: string;
  onWatchDocument?: () => Promise<unknown>;
}) {
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1400 });
  Object.defineProperty(window, 'innerHeight', { configurable: true, value: 900 });
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);
  paneStart.set(placement);
  localStorage.setItem('river-pilot-selected', THREAD_ID);
  localStorage.setItem(
    `river-pilot-workspace-${THREAD_ID}`,
    JSON.stringify({ tabs, active, document: '' }),
  );
  localStorage.setItem('river-pilot-pane-shown', 'shown');
  localStorage.setItem(`river-pilot-pane-right-${THREAD_ID}`, 'shown');

  native.invoke.mockImplementation(async (command) => {
    if (command === 'page_preview_open') {
      const session = `preview-sess-${nextSession++}`;
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: 'deadbeef',
      };
    }
    if (command === 'page_preview_close') return undefined;
    if (command === 'rows') {
      return {
        entries: [
          {
            tbl: 'threads',
            key: thread.id,
            thread: thread.id,
            seq: 1,
            row: { id: thread.id, body: thread },
          },
        ],
        through: 1,
      };
    }
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot') {
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config,
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
        needsHuman: [],
        capabilities: ['thread_diff', 'rich_html_briefs'],
      };
    }
    if (command === 'transcript_page')
      return { threadId: THREAD_ID, items: transcript, before: null };
    if (command === 'attach_host') return '';
    if (command === 'simulator_available') return false;
    if (command === 'watch_document' && onWatchDocument) return onWatchDocument();
    if (command === 'unwatch_document') return undefined;
    return undefined;
  });

  await act(async () => {
    root.render(<App />);
  });
  await vi.waitFor(() => {
    expect(container.querySelector('.messages-content')?.textContent).toContain('Check cobalt');
  });
  await settle();
}

beforeEach(() => {
  nextSession = 1;
  resetPlanStoreForTest();
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('Worker', InlineFindWorker);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    'matchMedia',
    (query: string) =>
      ({
        matches: false,
        media: query,
        addEventListener: () => {},
        removeEventListener: () => {},
        addListener: () => {},
        removeListener: () => {},
        dispatchEvent: () => false,
        onchange: null,
      }) as MediaQueryList,
  );
  Element.prototype.checkVisibility = () => true;
  HTMLElement.prototype.scrollIntoView = vi.fn();
  Range.prototype.getBoundingClientRect = () => new DOMRect(0, 40, 80, 16);
  Range.prototype.getClientRects = () => [new DOMRect(0, 40, 80, 16)] as unknown as DOMRectList;
  localStorage.clear();
  sessionStorage.clear();
  native.listeners.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

describe('side-pane search across Briefs, Rich HTML, Markdown, Changes, and iframes', () => {
  it('focuses BriefList search on Cmd+F, supports BriefBar Find button with match wrap-around and Aa case toggle on Markdown briefs', async () => {
    const briefsTab = { id: 'briefs', kind: 'briefs' };
    await mountApp({ tabs: [briefsTab], active: briefsTab.id });

    await vi.waitFor(() => {
      expect(container.querySelectorAll('.brief-list .file-list-entry').length).toBe(2);
    });

    // Click into Briefs list -> Cmd+F focuses the BriefList search box rather than a duplicate overlay.
    const briefList = container.querySelector<HTMLElement>('.brief-list')!;
    await act(async () => {
      briefList.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      briefList.click();
    });
    await act(async () => pressCmdF());
    await settle();

    const listSearch = container.querySelector<HTMLInputElement>(
      '.brief-list input[type="search"]',
    )!;
    expect(document.activeElement).toBe(listSearch);
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();

    // Open the Markdown brief in-place.
    const mdRow = [...container.querySelectorAll<HTMLElement>('.brief-list .file-list-entry')].find(
      (row) => row.textContent?.includes('Markdown brief'),
    )!;
    await act(async () => mdRow.click());
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Alpha Quartz one',
      );
    });

    // Click the BriefBar Find button -> opens in-brief find bar.
    const briefFindBtn = container.querySelector<HTMLButtonElement>(
      '.brief-bar button[aria-label="Find in brief"]',
    )!;
    expect(briefFindBtn).not.toBeNull();
    await act(async () => briefFindBtn.click());
    await settle();

    const findInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(document.activeElement).toBe(findInput);

    // Case-insensitive search finds all 3 occurrences of "Quartz".
    await typeFindQuery(findInput, 'Quartz');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        '1 of 3',
      );
    });

    // Enter advances and wraps around; Shift+Enter steps backward and wraps.
    await act(async () => {
      findInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('2 of 3');
    await act(async () => {
      findInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('3 of 3');
    await act(async () => {
      findInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('1 of 3');
    await act(async () => {
      findInput.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true }),
      );
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('3 of 3');

    // Toggle Aa (Match case) -> only 2 capitalized "Quartz" matches remain.
    const matchCase = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Match case"]',
    )!;
    await act(async () => matchCase.click());
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toMatch(
        /^[12] of 2$/,
      );
    });

    // Escape closes the find bar.
    await act(async () => {
      findInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
  });

  it('routes Cmd+F from inside a Rich HTML brief iframe into workspace find, steps matches, toggles case, and clears on Escape', async () => {
    const htmlTab = {
      id: `plan:${HTML_BRIEF_ID}`,
      kind: 'plan',
      artifactId: HTML_BRIEF_ID,
      threadId: THREAD_ID,
      artifactKind: 'brief',
    };
    await mountApp({ tabs: [htmlTab], active: htmlTab.id });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane iframe.html-preview')).not.toBeNull();
    });

    const iframe = container.querySelector<HTMLIFrameElement>(
      '.document-pane iframe.html-preview',
    )!;
    const session = sessionOf(iframe);
    const posted: Array<Record<string, unknown>> = [];
    Object.defineProperty(iframe, 'contentWindow', {
      configurable: true,
      value: {
        postMessage: vi.fn((msg: Record<string, unknown>) => {
          posted.push(msg);
        }),
      },
    });

    // First click chat so lastSurface starts as 'chat'.
    const chat = container.querySelector<HTMLElement>('.conversation .messages-content')!;
    await act(async () => {
      chat.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      chat.click();
    });

    // Simulate user clicking inside the Rich HTML brief iframe: isolated world sends `interact`
    // and iframe becomes `document.activeElement` (parent receives no pointerdown!).
    await act(async () => {
      iframe.focus();
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
    });

    // Native frame key delivers Cmd+F from inside the sandboxed iframe on macOS.
    const cmdF: FrameKey = {
      key: 'f',
      code: 'KeyF',
      metaKey: true,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      repeat: false,
    };
    await act(async () => {
      deliverFrameKey(cmdF, (event) => event.metaKey && event.key.toLowerCase() === 'f');
    });
    await settle();

    // Workspace find bar opened (NOT chat find)!
    expect(container.querySelector('.conversation .chat-find')).toBeNull();
    const findInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(findInput).not.toBeNull();
    expect(document.activeElement).toBe(findInput);

    // Typing "Garnet" sends literal `river-pilot.find` to the iframe.
    await typeFindQuery(findInput, 'Garnet');
    const findMsg = posted.find((m) => m.type === 'river-pilot.find')!;
    expect(findMsg).toMatchObject({ type: 'river-pilot.find', query: 'Garnet', matchCase: false });

    // Isolated world reports 3 matches, current 0.
    act(() => {
      deliverPagePreview({
        kind: 'find',
        session,
        id: Number(findMsg.id),
        count: 3,
        current: 0,
      });
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('1 of 3');

    // Enter sends `river-pilot.findStep` with delta +1; Shift+Enter sends delta -1.
    await act(async () => {
      findInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(posted.at(-1)).toMatchObject({
      type: 'river-pilot.findStep',
      id: findMsg.id,
      delta: 1,
    });
    act(() => {
      deliverPagePreview({
        kind: 'find',
        session,
        id: Number(findMsg.id),
        count: 3,
        current: 1,
      });
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe('2 of 3');

    await act(async () => {
      findInput.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true }),
      );
    });
    expect(posted.at(-1)).toMatchObject({
      type: 'river-pilot.findStep',
      id: findMsg.id,
      delta: -1,
    });

    // Toggle Match case (Aa) -> re-sends literal `river-pilot.find` with matchCase: true.
    const matchCase = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Match case"]',
    )!;
    await act(async () => matchCase.click());
    expect(posted.at(-1)).toMatchObject({
      type: 'river-pilot.find',
      query: 'Garnet',
      matchCase: true,
    });

    // Toggle Regex (.*) -> offloads regex matching to parent cancellable worker (`findRead` -> worker -> `findApply`).
    const regexToggle = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Use regular expression"]',
    )!;
    await act(async () => regexToggle.click());
    const readMsg = posted.at(-1)!;
    expect(readMsg).toMatchObject({ type: 'river-pilot.findRead' });
    await act(async () => {
      deliverPagePreview({
        kind: 'find_text',
        session,
        id: Number(readMsg.id),
        revision: 1,
        text: 'First Garnet reading.\nSecond garnet reading.\nThird Garnet reading.',
      });
    });
    await vi.waitFor(() => {
      expect(posted.at(-1)).toMatchObject({
        type: 'river-pilot.findApply',
        id: readMsg.id,
        revision: 1,
      });
    });
    const applyMsg = posted.at(-1) as { offsets: number[] };
    expect(applyMsg.offsets).toHaveLength(4); // 2 capitalized Garnet matches

    // Truncated zero-hit result reports "0+ results" rather than misleading "No results".
    act(() => {
      deliverPagePreview({
        kind: 'find',
        session,
        id: Number(readMsg.id),
        count: 0,
        current: 0,
        more: true,
      });
    });
    expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
      '0+ results',
    );

    // Clicking back into the iframe and pressing Escape closes the open workspace find bar.
    await act(async () => {
      iframe.focus();
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      deliverPagePreview({ kind: 'escape', session });
    });
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    expect(posted.some((m) => m.type === 'river-pilot.findClear')).toBe(true);
  });

  it('does not open a nonfunctional find bar on Windows HTML file previews where the isolated bridge is absent', async () => {
    const htmlFileTab = {
      id: 'file:/tmp/project/demo.html',
      kind: 'file',
      path: '/tmp/project/demo.html',
      cwd: '/tmp/project',
      host: null,
    };
    localStorage.setItem('river-pilot-file-view-/tmp/project/demo.html', 'preview');
    await mountApp({
      platform: 'Win32',
      tabs: [htmlFileTab],
      active: htmlFileTab.id,
      onWatchDocument: async () => ({
        path: '/tmp/project/demo.html',
        content: '<html><body><p>Hello Windows</p></body></html>',
        hash: 'h1',
      }),
    });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .html-file-preview')).not.toBeNull();
    });

    const headerFindBtn = container.querySelector<HTMLButtonElement>(
      '.strip-tools button[aria-label="Find in pane"]',
    )!;
    await act(async () => headerFindBtn.click());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
  });

  it('searches the Changes side-pane tab via the header Find button', async () => {
    const changesTab = { id: 'changes', kind: 'changes' };
    await mountApp({ tabs: [changesTab], active: changesTab.id });

    await vi.waitFor(() => {
      expect(container.querySelector('.changes')?.textContent).toContain('opalNeedle');
    });

    const headerFindBtn = container.querySelector<HTMLButtonElement>(
      '.strip-tools button[aria-label="Find in pane"]',
    )!;
    expect(headerFindBtn).not.toBeNull();
    await act(async () => headerFindBtn.click());
    await settle();

    const findInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(findInput).not.toBeNull();
    await typeFindQuery(findInput, 'opalNeedle');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toMatch(
        /^[12] of 2$/,
      );
    });
  });

  it('activates workspace Find on Cmd+F after clicking a heading in the portaled outline hover preview while chat was active', async () => {
    const resizeListeners = new Set<() => void>();
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(private readonly cb: ResizeObserverCallback) {
          resizeListeners.add(() => this.cb([], this as unknown as ResizeObserver));
        }
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );

    const planTab = {
      id: `artifact:${OUTLINE_PLAN_ID}`,
      kind: 'plan',
      artifactId: OUTLINE_PLAN_ID,
    };
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'First topaz paragraph',
      );
    });

    // Make the plan shell wide enough for the outline rail (>= 1020 px) and collapse the outline.
    const shell = container.querySelector<HTMLElement>('.document-pane .document-reader-shell')!;
    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    Object.defineProperty(shell, 'clientWidth', { get: () => 1200, configurable: true });
    Object.defineProperty(preview, 'clientWidth', { get: () => 1200, configurable: true });
    await act(async () => {
      resizeListeners.forEach((cb) => cb());
    });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .document-outline-toggle')).not.toBeNull();
    });
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('.document-pane .document-outline-toggle')!
        .click();
    });

    // Focus chat so `lastSurface` is `chat`.
    const composer = container.querySelector<HTMLElement>(
      '.conversation textarea[aria-label="Message"]',
    )!;
    await act(async () => {
      composer.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      composer.focus();
    });
    expect(container.querySelector<HTMLElement>('.app')?.dataset.activeSurface).toBe('chat');

    // Hover the collapsed outline button to open the portaled popover, then click a heading entry.
    const reopen = container.querySelector<HTMLButtonElement>(
      '.document-pane .document-outline-reopen',
    )!;
    await act(async () => {
      reopen.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      reopen.dispatchEvent(new MouseEvent('mouseenter', { bubbles: false }));
    });
    await vi.waitFor(() => {
      expect(document.querySelector('.document-outline-popover')).not.toBeNull();
    });

    const headingBtn = [
      ...document.querySelectorAll<HTMLButtonElement>(
        '.document-outline-popover .document-outline-list button',
      ),
    ].find((btn) => btn.textContent?.includes('Rollout'))!;
    expect(headingBtn).not.toBeNull();
    await act(async () => {
      headingBtn.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      headingBtn.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
      headingBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });

    expect(container.querySelector<HTMLElement>('.app')?.dataset.activeSurface).toBe('workspace');

    // Pressing Cmd+F must now open workspace Find for the navigated plan, not chat Find.
    await act(async () => pressCmdF());
    await settle();

    const workspaceFindInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    );
    expect(workspaceFindInput).not.toBeNull();
    expect(document.activeElement).toBe(workspaceFindInput);
    expect(container.querySelector('.conversation .chat-find')).toBeNull();
  });

  it('dismisses the portaled outline preview, then workspace Find, then the containing workspace sheet on sequential Escape presses', async () => {
    const resizeListeners = new Set<() => void>();
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(private readonly cb: ResizeObserverCallback) {
          resizeListeners.add(() => this.cb([], this as unknown as ResizeObserver));
        }
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );

    // Medium window (1090 px) with left sidebar hidden and wide stored workspace width (1160 px):
    // `.document-pane` opens as a workspace sheet (`data-sheet="workspace"`), wide enough to show the outline.
    localStorage.setItem('river-pilot-pane-left', 'hidden');
    localStorage.setItem('river-pilot-right', '1160');

    const planTab = {
      id: `artifact:${OUTLINE_PLAN_ID}`,
      kind: 'plan',
      artifactId: OUTLINE_PLAN_ID,
    };
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });

    // Switch window to medium (sheet) width and open the workspace sheet (`data-sheet="workspace"`).
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1090 });
    await act(async () => {
      window.dispatchEvent(new Event('resize'));
    });
    await settle();

    const showRight = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Show right pane"]',
    )!;
    expect(showRight).not.toBeNull();
    await act(async () => showRight.click());
    await settle();
    expect(container.querySelector<HTMLElement>('.app')?.dataset.sheet).toBe('workspace');

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'First topaz paragraph',
      );
    });

    // Make the plan shell wide enough for the outline rail (>= 1020 px) and collapse the outline.
    const shell = container.querySelector<HTMLElement>('.document-pane .document-reader-shell')!;
    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    Object.defineProperty(shell, 'clientWidth', { get: () => 1046, configurable: true });
    Object.defineProperty(preview, 'clientWidth', { get: () => 1046, configurable: true });
    await act(async () => {
      resizeListeners.forEach((cb) => cb());
    });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .document-outline-toggle')).not.toBeNull();
    });
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('.document-pane .document-outline-toggle')!
        .click();
    });

    // Open real workspace Find inside the sheet (`overSheet === true` -> registers `useEscapeOverlay`).
    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();

    // Focus the collapsed outline rail button to open the preview, then Tab into a portaled heading.
    const reopen = container.querySelector<HTMLButtonElement>(
      '.document-pane .document-outline-reopen',
    )!;
    await act(async () => {
      reopen.blur();
      reopen.focus();
    });
    await vi.waitFor(() => {
      expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
        'open',
      );
    });
    await act(async () => {
      reopen.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
      );
    });
    const focusedHeading = document.activeElement as HTMLElement;
    expect(document.querySelector('.document-outline-popover')?.contains(focusedHeading)).toBe(
      true,
    );

    // 1st Escape from the focused portaled heading closes the outline preview first, keeping Find and the sheet open.
    await act(async () => {
      focusedHeading.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(document.querySelector<HTMLElement>('.document-outline-popover')?.dataset.state).toBe(
      'closed',
    );
    expect(document.activeElement).toBe(reopen);
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();
    expect(container.querySelector<HTMLElement>('.app')?.dataset.sheet).toBe('workspace');

    // 2nd Escape from the reopen button inside `.document-pane` closes workspace Find, keeping the sheet open.
    await act(async () => {
      reopen.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    expect(container.querySelector<HTMLElement>('.app')?.dataset.sheet).toBe('workspace');

    // 3rd Escape closes the containing workspace sheet.
    await act(async () => {
      reopen.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(container.querySelector<HTMLElement>('.app')?.dataset.sheet).toBeUndefined();
  });

  it('executes the real page_preview.rs isolated-world find script with highlights, wrap-around, details reveal, regex handoff, style exclusion, and isTrusted gating', async () => {
    const rsPath = path.resolve(__dirname, '../src-tauri/src/page_preview.rs');
    const rs = fs.readFileSync(rsPath, 'utf8');
    const match = /const PREVIEW_WORLD_SCRIPT_TEMPLATE: &str = r#"([\s\S]*?)"#;/.exec(rs);
    expect(match).not.toBeNull();
    const script = match![1].replace('__RIVER_PILOT_PAGE_SCHEME__', 'river-pilot-page');

    const sent: Array<Record<string, unknown>> = [];
    const highlights = new Map<string, { priority?: number; ranges: Range[] }>();
    class MockHighlight {
      priority = 0;
      ranges: Range[] = [];
      constructor(...initial: Range[]) {
        this.ranges.push(...initial);
      }
      add(range: Range) {
        this.ranges.push(range);
      }
    }

    const require = createRequire(import.meta.url);
    const { JSDOM } = require('jsdom') as {
      JSDOM: new (
        html: string,
        options: { url: string; runScripts: 'outside-only' },
      ) => {
        window: Window & {
          eval(code: string): unknown;
          EventTarget: typeof EventTarget;
          MessageEvent: typeof MessageEvent;
          Range: typeof Range;
          close(): void;
        };
      };
    };
    const dom = new JSDOM(
      `<!doctype html><html><head><style>:root { --acc-bdr: #123; }</style></head><body>
        <main>
          <style>.x { color: red; }</style>
          <script>const garnet = "ignored";</script>
          <h1>Garnet Report</h1>
          <p>First garnet value.</p>
          <p id="unicode-sample">İx</p>
          <pre id="big-pre">${'line filler\n'.repeat(5000)}bottom-sentinel</pre>
          <pre id="long-line">${'a'.repeat(100_000)}${' hit'.repeat(200)}</pre>
          <details id="extra"><summary>Details</summary><p>Hidden Garnet inside details.</p></details>
        </main>
      </body></html>`,
      {
        url: 'river-pilot-page://sess-real-script/__riverPilot_index__.html',
        runScripts: 'outside-only',
      },
    );
    try {
      const win = dom.window as unknown as {
        webkit: unknown;
        Highlight: unknown;
        CSS: unknown;
        scrollBy: (x?: number, y?: number) => void;
        Range: typeof Range;
      };
      const scrollCalls: Array<[number, number]> = [];
      let nextRect: DOMRect = {
        top: 50,
        bottom: 66,
        left: 0,
        right: 80,
        width: 80,
        height: 16,
      } as DOMRect;
      win.webkit = {
        messageHandlers: {
          riverPilotPreview: {
            postMessage: (raw: string) => sent.push(JSON.parse(raw) as Record<string, unknown>),
          },
        },
      };
      win.Highlight = MockHighlight;
      win.CSS = { highlights };
      win.scrollBy = (x?: number, y?: number) => {
        scrollCalls.push([x ?? 0, y ?? 0]);
      };
      win.Range.prototype.getBoundingClientRect = () => nextRect;

      let messageHandler: ((event: MessageEvent) => void) | undefined;
      const origAdd = dom.window.EventTarget.prototype.addEventListener;
      dom.window.EventTarget.prototype.addEventListener = function (
        this: EventTarget,
        type: string,
        listener: EventListenerOrEventListenerObject | null,
        options?: boolean | AddEventListenerOptions,
      ) {
        if (this === dom.window && type === 'message' && typeof listener === 'function') {
          messageHandler = listener as (event: MessageEvent) => void;
        }
        return origAdd.call(this, type, listener, options);
      };

      dom.window.eval(script);
      expect(messageHandler).toBeDefined();

      // Untrusted forged MessageEvent (e.g. from an allowScripts=true page script) must be ignored.
      dom.window.dispatchEvent(
        new dom.window.MessageEvent('message', {
          data: { type: 'river-pilot.find', id: 99, query: 'Garnet', matchCase: false, cover: 40 },
          source: dom.window,
        }),
      );
      expect(sent).toHaveLength(0);

      // Trusted message from window.parent (as WebKit delivers `iframe.contentWindow.postMessage`).
      const post = async (data: Record<string, unknown>) => {
        messageHandler!({
          isTrusted: true,
          source: dom.window.parent,
          data,
        } as unknown as MessageEvent);
      };

      // CSS token inside <style> and JS variable inside <script> yield 0 matches.
      await post({
        type: 'river-pilot.find',
        id: 1,
        query: '--acc-bdr',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 1, count: 0, current: 0 });

      await post({
        type: 'river-pilot.find',
        id: 2,
        query: 'ignored',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 2, count: 0, current: 0 });

      // Case-insensitive literal "Garnet" finds all 3 visible/details matches and registers CSS highlights.
      await post({
        type: 'river-pilot.find',
        id: 3,
        query: 'Garnet',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 3, count: 3, current: 0 });
      expect(highlights.get('river-pilot-find')?.ranges).toHaveLength(3);
      expect(highlights.get('river-pilot-find-current')?.ranges).toHaveLength(1);

      // Stepping to the 3rd match opens the closed <details> ancestor!
      const details = dom.window.document.getElementById('extra') as HTMLDetailsElement;
      expect(details.open).toBe(false);
      await post({ type: 'river-pilot.findStep', id: 3, delta: 1, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 3, count: 3, current: 1 });
      await post({ type: 'river-pilot.findStep', id: 3, delta: 1, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 3, count: 3, current: 2 });
      expect(details.open).toBe(true);

      // Stepping past the last wraps around to 0; stepping backward wraps to 2.
      await post({ type: 'river-pilot.findStep', id: 3, delta: 1, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 3, count: 3, current: 0 });
      await post({ type: 'river-pilot.findStep', id: 3, delta: -1, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 3, count: 3, current: 2 });

      // Case-sensitive literal search ("Garnet", matchCase: true) finds only the 2 capitalized occurrences.
      await post({
        type: 'river-pilot.find',
        id: 4,
        query: 'Garnet',
        matchCase: true,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 4, count: 2 });

      // Regex handoff (`findRead` -> worker `answerFind` -> `findApply`) highlights matches without regex in iframe.
      await post({ type: 'river-pilot.findRead', id: 5 });
      const readReply = sent.at(-1) as { kind: string; id: number; revision: number; text: string };
      expect(readReply.kind).toBe('find_text');
      expect(readReply.text).toContain('Garnet Report');
      expect(readReply.text).not.toContain('--acc-bdr');
      const { found } = answerFind(
        {
          id: 5,
          source: 'Garnet\\s+\\w+',
          flags: 'gi',
          keys: [readReply.revision],
          texts: [[readReply.revision, readReply.text]],
          known: [null],
        },
        new Map(),
      );
      await post({
        type: 'river-pilot.findApply',
        id: 5,
        revision: readReply.revision,
        offsets: found[0]?.offsets ?? [],
        more: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 5, count: 3 });

      // Unicode case-folding length expansion ("İ" -> "i\u0307") preserves exact DOM offsets.
      await post({ type: 'river-pilot.find', id: 6, query: 'x', matchCase: false, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 6, count: 1, current: 0 });
      expect(highlights.get('river-pilot-find-current')?.ranges[0]?.toString()).toBe('x');

      await post({ type: 'river-pilot.find', id: 7, query: 'İ', matchCase: false, cover: 40 });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 7, count: 1, current: 0 });
      expect(highlights.get('river-pilot-find-current')?.ranges[0]?.toString()).toBe('İ');

      // Large 5,000-line <pre> finds a match on the final line in a single linear pass.
      await post({
        type: 'river-pilot.find',
        id: 8,
        query: 'bottom-sentinel',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({
        kind: 'find',
        id: 8,
        count: 1,
        current: 0,
        more: false,
      });

      // Many matches near the end of a 100 KiB single line finish in one linear pass.
      await post({
        type: 'river-pilot.find',
        id: 81,
        query: 'hit',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 81, count: 200, more: false });

      // Truncated zero-hit apply preserves `more: true` instead of clearing it before sending.
      await post({
        type: 'river-pilot.findApply',
        id: 5,
        revision: readReply.revision,
        offsets: [],
        more: true,
        cover: 40,
      });
      // Re-run readFindText + empty truncated apply so `id === findId`.
      await post({ type: 'river-pilot.findRead', id: 82 });
      const readReply82 = sent.at(-1) as { revision: number };
      await post({
        type: 'river-pilot.findApply',
        id: 82,
        revision: readReply82.revision,
        offsets: [],
        more: true,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 82, count: 0, current: 0, more: true });

      // DOM mutation while a literal search is active refreshes match count automatically.
      await post({
        type: 'river-pilot.find',
        id: 83,
        query: 'dyn-needle',
        matchCase: false,
        cover: 40,
      });
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 83, count: 0 });
      const added = dom.window.document.createElement('p');
      added.textContent = 'Appeared dyn-needle twice: dyn-needle';
      dom.window.document.body.appendChild(added);
      await new Promise((done) => setTimeout(done, 320));
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 83, count: 2 });

      // Delayed findApply from an older snapshot revision after a newer read is dropped.
      await post({ type: 'river-pilot.findRead', id: 85 });
      const revA = (sent.at(-1) as { revision: number }).revision;
      const inserted = dom.window.document.createElement('p');
      inserted.textContent = 'Prepended banner text';
      dom.window.document.body.prepend(inserted);
      await new Promise((done) => setTimeout(done, 5));
      await post({ type: 'river-pilot.findRead', id: 85 });
      const revB = (sent.at(-1) as { revision: number }).revision;
      expect(revB).not.toBe(revA);
      const beforeDropCount = sent.length;
      await post({
        type: 'river-pilot.findApply',
        id: 85,
        revision: revA,
        offsets: [0, 6],
        more: false,
        cover: 40,
      });
      expect(sent.length).toBe(beforeDropCount);
      inserted.remove();

      // Exhausted retries on a continuously mutating DOM reject stale offsets and report incomplete search.
      await post({ type: 'river-pilot.findRead', id: 84 });
      for (let retry = 0; retry < 3; retry++) {
        const currentRev = (sent.at(-1) as { revision: number }).revision;
        const mut = dom.window.document.createElement('p');
        mut.textContent = `mutated-${retry}`;
        dom.window.document.body.appendChild(mut);
        await new Promise((done) => setTimeout(done, 5));
        await post({
          type: 'river-pilot.findApply',
          id: 84,
          revision: currentRev,
          offsets: [0, 5],
          more: false,
          cover: 40,
        });
      }
      expect(sent.at(-1)).toMatchObject({ kind: 'find', id: 84, count: 0, current: 0, more: true });

      // Horizontal viewport overflow scrolls X to reveal matches in wide tables / unwrapped <pre>.
      scrollCalls.length = 0;
      nextRect = {
        top: 50,
        bottom: 66,
        left: 1800,
        right: 1880,
        width: 80,
        height: 16,
      } as DOMRect;
      await post({
        type: 'river-pilot.find',
        id: 9,
        query: 'bottom-sentinel',
        matchCase: false,
        cover: 40,
      });
      expect(scrollCalls.some(([dx]) => dx > 0)).toBe(true);

      // Clear removes highlights.
      await post({ type: 'river-pilot.findClear' });
      expect(highlights.has('river-pilot-find')).toBe(false);
      expect(highlights.has('river-pilot-find-current')).toBe(false);

      // Fallback selection mode (no Highlight API): replaces selection while searching,
      // syncs selection to host, and restores user's original selection on clear.
      win.Highlight = undefined;
      win.CSS = {};
      const firstPara = dom.window.document.querySelector('p')!.firstChild!;
      const userRange = dom.window.document.createRange();
      userRange.setStart(firstPara, 0);
      userRange.setEnd(firstPara, 5); // "First"
      const sel = dom.window.getSelection()!;
      sel.removeAllRanges();
      sel.addRange(userRange);
      expect(sel.toString()).toBe('First');

      await post({ type: 'river-pilot.find', id: 10, query: 'Report', matchCase: true, cover: 40 });
      expect(sel.toString()).toBe('Report');
      expect(sent.some((m) => m.kind === 'selection' && m.text === 'Report')).toBe(true);

      await post({ type: 'river-pilot.findClear' });
      expect(sel.toString()).toBe('First');
      expect(sent.at(-1)).toMatchObject({ kind: 'selection', text: 'First' });
    } finally {
      dom.window.close();
    }
  });
});
