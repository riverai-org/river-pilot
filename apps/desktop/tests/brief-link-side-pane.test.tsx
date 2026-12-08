// @vitest-environment jsdom
/**
 * End-to-end desktop UX tests for clicking `brief:<id>` links across all
 * surfaces (chat Markdown, Needs-you / Inbox cards, Rich HTML briefs, and
 * plans in RecordPane):
 * - Opens the brief in the right-hand workspace side pane (`RecordPane`)
 *   WITHOUT jumping/switching the active sidebar thread to the brief's owner.
 * - Cross-thread and cross-host briefs load via the `#29140` `threadId`-hinted
 *   peer lookup, render Markdown and Rich HTML inline, preserve owner metadata
 *   and actions (Archive with remote host, Link to chat), and still jump to
 *   the owner thread when the user explicitly clicks the owner chip in BriefBar.
 * - `plan:<id>` links to plans continue to navigate to their owner thread.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, workflow } from '../src/api';
import { RICH_HTML_BRIEFS_CAPABILITY } from '../src/briefHtml';
import { runAction } from '../src/keys';
import { parseMarkdownTree } from '../src/markdownTree';
import { NAVIGATION_KEY, type NavigationState } from '../src/navigation';
import { deliverPagePreview } from '../src/pagePreview';
import {
  defaultConfig,
  type Artifact,
  type Item,
  type NeedsHuman,
  type PlanSummary,
  type Thread,
} from '../src/types';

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

const WORKER_PLAN = '655030ad-1111-4222-8333-444455556666';
const HOME_PLAN = '755030ad-1111-4222-8333-444455556667';
const WORKER_BRIEF = 'b71ef000-0000-4000-8000-000000000004';
const HTML_BRIEF = 'b71ef000-0000-4000-8000-000000000005';
const REMOTE_BRIEF = 'b71ef000-0000-4000-8000-000000000006';

const artifacts: Record<string, Artifact> = {
  [WORKER_PLAN]: {
    id: WORKER_PLAN,
    threadId: 'worker',
    kind: 'plan',
    title: 'Worker Rollout Plan',
    summary: 'Rollout plan owned by worker',
    text: '# Worker Rollout Plan\n\nPlan steps owned by worker.',
    revision: 1,
    at: '2026-12-06T20:00:00Z',
  },
  [HOME_PLAN]: {
    id: HOME_PLAN,
    threadId: 'home',
    kind: 'plan',
    title: 'Home Plan',
    summary: 'Plan referencing a cross-thread brief',
    text: `# Home Plan\n\nCross-thread reference: [Worker Markdown Brief](brief:${WORKER_BRIEF}).`,
    revision: 1,
    at: '2026-12-06T20:01:00Z',
  },
  [WORKER_BRIEF]: {
    id: WORKER_BRIEF,
    threadId: 'worker',
    kind: 'brief',
    title: 'Worker Markdown Brief',
    summary: 'Cross-thread markdown brief',
    text: '# Worker Markdown Brief\n\nUNIQUE_WORKER_BRIEF_BODY',
    revision: 2,
    at: '2026-12-06T20:02:00Z',
    unread: false,
    archived: false,
  },
  [HTML_BRIEF]: {
    id: HTML_BRIEF,
    threadId: 'worker',
    kind: 'brief',
    title: 'Worker HTML Brief',
    summary: 'Rich HTML brief linking to remote brief',
    text: `Fallback linking [Remote HTML Report](brief:${REMOTE_BRIEF})`,
    html: `<!doctype html><html><body><h1>Worker HTML Brief</h1><a href="brief:${REMOTE_BRIEF}">Remote HTML Report</a></body></html>`,
    revision: 1,
    at: '2026-12-06T20:03:00Z',
    unread: false,
    archived: false,
  },
  [REMOTE_BRIEF]: {
    id: REMOTE_BRIEF,
    threadId: 'remote-worker',
    host: 'peer-1',
    kind: 'brief',
    title: 'Remote HTML Report',
    summary: 'Cross-host rich HTML brief',
    text: '# Remote HTML Report\n\nFallback markdown body.',
    html: '<!doctype html><html><body><h1>Remote HTML Report</h1><p>UNIQUE_REMOTE_HTML_BRIEF</p></body></html>',
    revision: 1,
    at: '2026-12-06T20:04:00Z',
    unread: false,
    archived: false,
  },
};

function summaryOf(artifact: Artifact): PlanSummary {
  return {
    id: artifact.id,
    threadId: artifact.threadId,
    host: artifact.host,
    kind: artifact.kind,
    title: artifact.title,
    summary: artifact.summary,
    revision: artifact.revision,
    at: artifact.at,
    unread: artifact.unread,
    archived: artifact.archived,
  };
}

const PLAN_SUMMARIES: PlanSummary[] = Object.values(artifacts).map(summaryOf);

vi.mock('../src/api', async (original) => {
  const actual = await original<typeof import('../src/api')>();
  return {
    ...actual,
    act: vi.fn(),
    saveThread: vi.fn(async () => ({})),
    workflow: vi.fn(
      async (threadId: string, operation: string, input?: Record<string, unknown>) => {
        if (operation === 'plans') return { plans: PLAN_SUMMARIES };
        if (operation === 'plan') {
          const id = String(input?.id ?? '');
          return artifacts[id] ?? null;
        }
        if (operation === 'set_brief_state') return { ok: true };
        if (operation === 'prs') return { prs: [] };
        if (operation === 'details') {
          return { threadId, milestones: [], artifacts: [] };
        }
        return new Promise(() => {});
      },
    ),
    backend: vi.fn(async (method: string) =>
      method === 'daily_moments' ? [] : { docs: [], skills: [], invalidSkills: [] },
    ),
  };
});

vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/PullRequestsPage', () => ({ PullRequestsPage: () => null }));
vi.mock('../src/ThreadChanges', () => ({ ThreadChanges: () => null }));
vi.mock('../src/ThreadInstructions', () => ({
  Scratchpad: () => null,
  ThreadInstructions: () => null,
}));
vi.mock('../src/OrphanDrafts', () => ({ OrphanDrafts: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', async (original) => ({
  ...(await original<typeof import('../src/Toast')>()),
  Toast: () => null,
}));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgptOffered: () => false,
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

function makeThread(id: string, overrides: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: '/tmp/project',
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
    ...overrides,
  };
}

const HOME_MESSAGE: Item = {
  id: 'msg-home',
  seq: 1,
  threadId: 'home',
  kind: 'assistant',
  state: 'complete',
  text: [
    `Review [Worker Markdown Brief](brief:${WORKER_BRIEF}) or [Worker HTML Brief](brief:${HTML_BRIEF}).`,
    `Also see [Worker Rollout Plan](plan:${WORKER_PLAN}).`,
  ].join('\n\n'),
};

const INBOX_NEED: NeedsHuman = {
  id: 'need-1',
  dismissed: false,
  version: '1',
  threadId: 'worker',
  threadTitle: 'Worker Thread',
  kind: 'decision',
  title: 'Review remote brief before deploy',
  blockedOn: 'Confirm after reading the brief.',
  context: `See [Worker Markdown Brief](brief:${WORKER_BRIEF}) for the latest results.`,
  question: {
    id: 'q-need-1',
    seq: 2,
    threadId: 'worker',
    kind: 'question',
    state: 'pending',
    text: 'Ship with the latest findings?',
    request: {
      id: 'req-need-1',
      question: true,
      questions: [{ id: 'q1', question: 'Ship with the latest findings?', options: ['Yes', 'No'] }],
    },
  },
  url: '',
  since: '2026-12-06T20:10:00Z',
  priority: 'p1',
};

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;
let previewCounter = 0;
let openedPreviewSessions: Array<{ session: string; html: string }> = [];
const innerWidth = window.innerWidth;

const app = () => container.querySelector<HTMLElement>('.app')!;
const selected = () =>
  container.querySelector<HTMLElement>('.thread-row.selected')?.dataset.thread ?? '';
const rightPaneState = () => app().dataset.right;
const frontTab = () =>
  container.querySelector('.document-pane [role="tab"][aria-selected="true"]')?.id ?? null;

async function click(selector: string) {
  const target = container.querySelector<HTMLElement>(selector);
  expect(target, selector).not.toBeNull();
  await act(async () => target!.click());
}

async function navigateBack() {
  await act(async () => {
    const popped = new Promise((done) => window.addEventListener('popstate', done, { once: true }));
    runAction('navigate_back');
    await popped;
  });
}

async function startApp(
  options: {
    selectedThread?: string;
    rightPane?: 'shown' | 'hidden';
    placement?: 'beside' | 'takeover';
    width?: number;
    destination?: 'inbox';
    needsHuman?: NeedsHuman[];
    homeWorkspace?: Record<string, unknown>;
  } = {},
) {
  const {
    selectedThread = 'home',
    rightPane = 'hidden',
    placement = 'beside',
    width = 1440,
    destination,
    needsHuman = [],
    homeWorkspace,
  } = options;
  window.innerWidth = width;
  storage = new Map([
    ['river-pilot-selected', selectedThread],
    ['river-pilot-pane-per-thread', 'thread'],
    ['river-pilot-pane-start', placement],
    ['river-pilot-pane-left', 'shown'],
    [`river-pilot-pane-right-${selectedThread || 'empty'}`, rightPane],
  ]);
  if (homeWorkspace) {
    storage.set(
      `river-pilot-workspace-${selectedThread || 'empty'}`,
      JSON.stringify(homeWorkspace),
    );
  }
  if (destination) {
    const navState: NavigationState = {
      back: [],
      current: {
        location: {
          ...(selectedThread ? { thread: selectedThread } : {}),
          destination,
        },
      },
      forward: [],
    };
    sessionStorage.setItem(NAVIGATION_KEY, JSON.stringify(navState));
  }

  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
    key: (at: number) => [...storage.keys()][at] ?? null,
    get length() {
      return storage.size;
    },
  });

  const threads = [
    makeThread('home', { title: 'Home Thread', position: 0 }),
    makeThread('worker', { title: 'Worker Thread', position: 1 }),
    makeThread('remote-worker', { title: 'Remote Worker', host: 'peer-1', position: 2 }),
  ];

  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') {
      return {
        entries: threads.map((each) => ({
          tbl: 'threads',
          key: each.id,
          thread: each.id,
          seq: 1,
          row: { id: each.id, body: each },
        })),
        through: 1,
      };
    }
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'hosts') {
      return {
        self: {
          id: 'self-host',
          name: 'Local',
          capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
        },
        peers: [
          {
            id: 'peer-1',
            name: 'Remote VM',
            status: 'connected',
            capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
          },
        ],
      };
    }
    if (command === 'snapshot') {
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: {
          ...defaultConfig,
          defaultWorkspace: '/tmp/project',
          briefs: { richHtml: true },
        },
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
        needsHuman,
      };
    }
    if (command === 'transcript_page') {
      return {
        threadId: args?.threadId,
        items: args?.threadId === 'home' ? [HOME_MESSAGE] : [],
        before: null,
      };
    }
    if (command === 'page_preview_open') {
      const session = `brief-preview-${++previewCounter}`;
      openedPreviewSessions.push({ session, html: String(args?.html ?? '') });
      return {
        session,
        url: `river-pilot-page://localhost/${session}/index.html`,
        sha256: `sha-${previewCounter}`,
      };
    }
    if (command === 'page_preview_close') return null;
    if (command === 'compose_load_draft') return null;
    if (command === 'compose_save_draft') return null;
    return null;
  });

  await act(async () => root.render(<App />));
  if (destination === 'inbox') {
    await vi.waitFor(() =>
      expect(container.querySelector('.destination-page[data-destination="inbox"]')).not.toBeNull(),
    );
  } else if (selectedThread) {
    await vi.waitFor(() => expect(selected()).toBe(selectedThread));
  }
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  window.innerWidth = 1440;
  document.documentElement.dataset.mac = '1';
  previewCounter = 0;
  openedPreviewSessions = [];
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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = () => {};
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  window.innerWidth = innerWidth;
  delete document.documentElement.dataset.mac;
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('clicking brief:<id> links opens in the side workspace pane without jumping threads', () => {
  it('opens a cross-thread brief from chat Markdown in the current thread side pane, keeps active thread, re-reveals when hidden, and lets BriefBar jump to owner intentionally', async () => {
    await startApp({ selectedThread: 'home', rightPane: 'hidden' });
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`),
      ).not.toBeNull(),
    );

    // Clicking the brief link owned by `worker` opens it in `home`'s side pane without jumping threads.
    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    expect(rightPaneState()).toBe('shown');
    await vi.waitFor(() =>
      expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
        'UNIQUE_WORKER_BRIEF_BODY',
      ),
    );
    expect(container.querySelector('.brief-bar-owner')?.textContent).toContain('Worker Thread');

    // Hiding the right pane and clicking the same brief link re-reveals the side pane without jumping threads.
    await click('button[aria-label="Hide right pane"]');
    expect(rightPaneState()).toBe('hidden');
    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    expect(rightPaneState()).toBe('shown');
    expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`);
    expect(selected()).toBe('home');

    // Explicitly clicking the owner thread chip in BriefBar DOES jump to the owner thread while keeping the brief open.
    await click('.brief-bar-owner');
    await vi.waitFor(() => expect(selected()).toBe('worker'));
    expect(rightPaneState()).toBe('shown');
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));

    // Returning to `home` and clicking a `plan:<id>` chip owned by `worker` still navigates to `worker`.
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    await click(`[data-link-kind="plan"][data-link-id="${WORKER_PLAN}"]`);
    await vi.waitFor(() =>
      expect([selected(), frontTab()]).toEqual(['worker', `tab-plan:${WORKER_PLAN}`]),
    );
  });

  it('opens a brief link from an Inbox Needs-you card in the side pane without hijacking the selected thread, and Back returns to Inbox', async () => {
    await startApp({
      selectedThread: 'home',
      rightPane: 'hidden',
      destination: 'inbox',
      needsHuman: [INBOX_NEED],
    });
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`),
      ).not.toBeNull(),
    );

    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    expect(rightPaneState()).toBe('shown');
    await vi.waitFor(() =>
      expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
        'UNIQUE_WORKER_BRIEF_BODY',
      ),
    );

    // Navigating Back returns to the Inbox page.
    await navigateBack();
    await vi.waitFor(() =>
      expect(container.querySelector('.destination-page[data-destination="inbox"]')).not.toBeNull(),
    );
  });

  it('opens a brief link from an Inbox Needs-you card without selecting the brief owner when no thread is selected', async () => {
    await startApp({
      selectedThread: '',
      rightPane: 'hidden',
      destination: 'inbox',
      needsHuman: [INBOX_NEED],
    });
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`),
      ).not.toBeNull(),
    );

    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('');
    expect(rightPaneState()).toBe('shown');
    await vi.waitFor(() =>
      expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
        'UNIQUE_WORKER_BRIEF_BODY',
      ),
    );
    expect(container.querySelector('.brief-bar-owner')?.textContent).toContain('Worker Thread');
  });

  it('opens a cross-host Rich HTML brief from a Rich HTML brief link in the side pane with hinted peer lookup and remote archive support without jumping threads', async () => {
    await startApp({ selectedThread: 'home', rightPane: 'hidden' });
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${HTML_BRIEF}"]`),
      ).not.toBeNull(),
    );

    // Open the first Rich HTML brief (owned by `worker`) from `home`'s chat.
    await click(`[data-link-kind="brief"][data-link-id="${HTML_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${HTML_BRIEF}`));
    expect(selected()).toBe('home');
    await vi.waitFor(() =>
      expect(openedPreviewSessions.some((entry) => entry.html.includes('Worker HTML Brief'))).toBe(
        true,
      ),
    );
    const firstSession = openedPreviewSessions.find((entry) =>
      entry.html.includes('Worker HTML Brief'),
    )!.session;

    // Click `brief:${REMOTE_BRIEF}` (owned by `remote-worker` on `peer-1`) inside the Rich HTML brief.
    await act(async () => {
      deliverPagePreview({ kind: 'link', session: firstSession, href: `brief:${REMOTE_BRIEF}` });
    });

    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${REMOTE_BRIEF}`));
    expect(selected()).toBe('home');
    expect(rightPaneState()).toBe('shown');

    // Verify fast `threadId`-hinted peer lookup (`#29140`) was used.
    expect(vi.mocked(workflow)).toHaveBeenCalledWith('', 'plan', {
      id: REMOTE_BRIEF,
      threadId: 'remote-worker',
    });

    // Verify the remote Rich HTML brief renders inline and shows its remote owner in BriefBar.
    await vi.waitFor(() =>
      expect(
        openedPreviewSessions.some((entry) => entry.html.includes('UNIQUE_REMOTE_HTML_BRIEF')),
      ).toBe(true),
    );
    const activePanel = container.querySelector('.workspace-panel:not([hidden])')!;
    expect(activePanel.querySelector('.brief-bar-owner')?.textContent).toContain('Remote Worker');

    // Archiving the remote cross-thread brief forwards the remote host (`peer-1`) to `set_brief_state`.
    const archiveButton = activePanel.querySelector<HTMLButtonElement>(
      'button[aria-label="Archive"]',
    )!;
    expect(archiveButton).not.toBeNull();
    await act(async () => archiveButton.click());
    await vi.waitFor(() =>
      expect(vi.mocked(workflow)).toHaveBeenCalledWith(
        'remote-worker',
        'set_brief_state',
        expect.objectContaining({ id: REMOTE_BRIEF, host: 'peer-1', archived: true }),
      ),
    );
    expect(selected()).toBe('home');
  });

  it('opens a cross-thread brief clicked inside a Plan pane in the side pane without jumping threads', async () => {
    await startApp({
      selectedThread: 'home',
      rightPane: 'shown',
      homeWorkspace: {
        tabs: [
          {
            id: `plan:${HOME_PLAN}`,
            kind: 'plan',
            artifactId: HOME_PLAN,
            threadId: 'home',
            artifactKind: 'plan',
          },
        ],
        active: `plan:${HOME_PLAN}`,
        document: '',
      },
    });
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${HOME_PLAN}`));
    await vi.waitFor(() =>
      expect(
        container.querySelector(
          `.document-pane [data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`,
        ),
      ).not.toBeNull(),
    );

    await click(`.document-pane [data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    await vi.waitFor(() =>
      expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
        'UNIQUE_WORKER_BRIEF_BODY',
      ),
    );
  });

  it('opens and re-reveals a cross-thread brief in takeover mode without jumping threads', async () => {
    await startApp({ selectedThread: 'home', rightPane: 'hidden', placement: 'takeover' });
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`),
      ).not.toBeNull(),
    );

    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    expect(rightPaneState()).toBe('shown');

    // Switching back to the current thread's chat tab and re-clicking the brief link re-reveals it without jumping.
    await click('.document-pane .chat-tab');
    expect(rightPaneState()).toBe('hidden');
    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    expect(rightPaneState()).toBe('shown');
    expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`);
    expect(selected()).toBe('home');
  });

  it('opens and re-reveals a cross-thread brief in a workspace sheet in narrow/medium layout without jumping threads', async () => {
    await startApp({
      selectedThread: 'home',
      rightPane: 'hidden',
      placement: 'beside',
      width: 900,
    });
    expect(app().dataset.layout).toBe('medium');
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`),
      ).not.toBeNull(),
    );

    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    expect(app().dataset.sheet).toBe('workspace');
    expect(rightPaneState()).toBe('shown');

    // Closing the sheet and re-clicking the brief link reopens the sheet without jumping threads.
    await click('button[aria-label="Close workspace pane"]');
    expect(app().dataset.sheet).toBeUndefined();
    expect(rightPaneState()).toBe('hidden');
    await click(`[data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`);
    expect(app().dataset.sheet).toBe('workspace');
    expect(rightPaneState()).toBe('shown');
    expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`);
    expect(selected()).toBe('home');
  });

  it('auto-links bare brief:<id> in an Inbox Needs-you card context and opens it in the side pane without jumping threads', async () => {
    const bareNeed: NeedsHuman = {
      ...INBOX_NEED,
      id: 'need-bare-brief',
      context: `Details: brief:${WORKER_BRIEF}.`,
    };
    await startApp({
      selectedThread: 'home',
      rightPane: 'hidden',
      destination: 'inbox',
      needsHuman: [bareNeed],
    });
    await vi.waitFor(() =>
      expect(
        container.querySelector(
          `.need-brief [data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`,
        ),
      ).not.toBeNull(),
    );

    const briefChip = container.querySelector<HTMLButtonElement>(
      `.need-brief [data-link-kind="brief"][data-link-id="${WORKER_BRIEF}"]`,
    )!;
    expect(briefChip.nextSibling?.textContent).toBe('.');

    await act(async () => briefChip.click());
    await vi.waitFor(() => expect(frontTab()).toBe(`tab-plan:${WORKER_BRIEF}`));
    expect(selected()).toBe('home');
    expect(rightPaneState()).toBe('shown');
    await vi.waitFor(() =>
      expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
        'UNIQUE_WORKER_BRIEF_BODY',
      ),
    );
  });
});
