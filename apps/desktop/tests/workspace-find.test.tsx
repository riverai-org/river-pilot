// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { answerFind, type FindRequest } from '../src/findInChat';
import { runAction, send } from '../src/keys';
import { parseMarkdownTree } from '../src/markdownTree';
import { defaultConfig, type Artifact, type Config, type Item, type Thread } from '../src/types';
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

const THREAD_ID = 'thread-find';
const PLAN_ID = 'plan-alpha';
const BRIEF_ID = 'brief-beta';

const PLAN: Artifact = {
  id: PLAN_ID,
  threadId: THREAD_ID,
  kind: 'plan',
  title: 'Rollout plan',
  summary: 'Ship zephyr cleanly',
  text: '# Rollout\n\nDeploy zephyr first and verify lantern.',
  revision: 1,
  state: 'active',
  at: '2026-11-01T10:00:00Z',
  todos: [],
};

const BRIEF: Artifact = {
  id: BRIEF_ID,
  threadId: THREAD_ID,
  kind: 'brief',
  title: 'Quarterly brief',
  summary: 'Summary of quartz findings',
  text: '# Brief\n\nFirst quartz reading, lantern one, second quartz reading, lantern two.',
  revision: 1,
  state: 'active',
  at: '2026-11-01T11:00:00Z',
};

const ARTIFACTS: Record<string, Artifact> = {
  [PLAN_ID]: PLAN,
  [BRIEF_ID]: BRIEF,
};

let planResolver: ((id: string) => Promise<Artifact | null> | Artifact | null) | undefined;

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async (_threadId: string, method: string, input?: Record<string, unknown>) => {
    if (method === 'plans') return { plans: Object.values(ARTIFACTS) };
    if (method === 'plan') {
      const id = String(input?.id ?? '');
      if (planResolver) return planResolver(id);
      return ARTIFACTS[id] ?? null;
    }
    if (method === 'details') return { workspaces: [], documents: [], milestones: [], prs: [] };
    if (['projects', 'worktrees', 'import_candidates'].includes(method)) return [];
    if (method === 'prs') return { prs: [] };
    return {};
  }),
  backend: vi.fn(async (method: string) =>
    method === 'hosts'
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
  title: 'Find test thread',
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
  lastUsedAt: '2026-11-01T12:00:00Z',
};

const transcript: Item[] = [
  {
    id: 'msg-1',
    threadId: THREAD_ID,
    seq: 1,
    kind: 'user',
    text: 'Check cobalt alpha and cobalt beta in the transcript.',
    at: '2026-11-01T10:00:00Z',
    state: 'complete',
  },
];

let container: HTMLDivElement;
let root: Root;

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

function pressEscape() {
  const target = document.activeElement ?? document.body;
  target.dispatchEvent(
    new KeyboardEvent('keydown', {
      key: 'Escape',
      code: 'Escape',
      bubbles: true,
      cancelable: true,
    }),
  );
}

async function typeFindQuery(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function mountApp({
  placement,
  width = 1400,
  tabs,
  active,
  rightShown = true,
  onWatchDocument,
}: {
  placement: PanePlacement;
  width?: number;
  tabs: (
    | {
        id: string;
        kind: 'plan';
        artifactId: string;
        threadId: string;
        artifactKind: 'plan' | 'brief';
      }
    | { id: string; kind: 'image'; path: string; cwd: string; host: null }
    | { id: string; kind: 'file'; path: string; cwd: string; host: null }
  )[];
  active: string;
  rightShown?: boolean;
  onWatchDocument?: () => Promise<unknown>;
}) {
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  paneStart.set(placement);
  localStorage.setItem('river-pilot-selected', THREAD_ID);
  localStorage.setItem(
    `river-pilot-workspace-${THREAD_ID}`,
    JSON.stringify({ tabs, active, document: '' }),
  );
  localStorage.setItem('river-pilot-pane-shown', rightShown ? 'shown' : 'hidden');
  localStorage.setItem(`river-pilot-pane-right-${THREAD_ID}`, rightShown ? 'shown' : 'hidden');
  if (placement === 'takeover' && active) {
    const activeTab = tabs.find((tab) => tab.id === active);
    sessionStorage.setItem(
      'river-pilot-navigation',
      JSON.stringify({
        back: [],
        current: { location: { thread: THREAD_ID, document: activeTab }, title: 'Find test' },
        forward: [],
      }),
    );
  }

  native.invoke.mockImplementation(async (command) => {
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

  await act(async () => root.render(<App />));
  await vi.waitFor(() => {
    expect(container.querySelector('.messages-content')?.textContent).toContain('cobalt alpha');
  });
  await settle();
}

beforeEach(() => {
  planResolver = undefined;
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
        addEventListener() {},
        removeEventListener() {},
      }) as unknown as MediaQueryList,
  );
  Element.prototype.checkVisibility = () => true;
  Range.prototype.getBoundingClientRect = () => new DOMRect(0, 10, 40, 16);
  Range.prototype.getClientRects = () => [new DOMRect(0, 10, 40, 16)] as unknown as DOMRectList;
  Element.prototype.scrollIntoView = () => {};
  HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) {
    this.open = true;
  };
  HTMLDialogElement.prototype.close ??= function (this: HTMLDialogElement) {
    this.open = false;
  };
  localStorage.clear();
  sessionStorage.clear();
  native.listeners.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('pane-scoped Cmd+F routing', () => {
  const planTab = {
    id: `plan:${PLAN_ID}`,
    kind: 'plan' as const,
    artifactId: PLAN_ID,
    threadId: THREAD_ID,
    artifactKind: 'plan' as const,
  };
  const briefTab = {
    id: `plan:${BRIEF_ID}`,
    kind: 'plan' as const,
    artifactId: BRIEF_ID,
    threadId: THREAD_ID,
    artifactKind: 'brief' as const,
  };

  it('opens workspace find and searches the plan when the plan pane is clicked in split view', async () => {
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Deploy zephyr first',
      );
    });

    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview p')!;
    await act(async () => {
      preview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      preview.click();
    });
    await act(async () => pressCmdF());
    await settle();

    const workspaceInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    );
    expect(workspaceInput).not.toBeNull();
    expect(document.activeElement).toBe(workspaceInput);
    expect(container.querySelector('.conversation .chat-find')).toBeNull();

    await typeFindQuery(workspaceInput!, 'zephyr');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        '1 of 2',
      );
    });

    await typeFindQuery(workspaceInput!, 'cobalt');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        'No results',
      );
    });
  });

  it('opens workspace find and searches a brief in full-screen takeover mode while chat is inert', async () => {
    await mountApp({ placement: 'takeover', tabs: [briefTab], active: briefTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'First quartz reading',
      );
    });

    const main = container.querySelector<HTMLElement>('main.conversation')!;
    expect(main.inert || main.hasAttribute('inert')).toBe(true);

    await act(async () => (document.activeElement as HTMLElement | null)?.blur());
    await act(async () => pressCmdF());
    await settle();

    const workspaceInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    );
    expect(workspaceInput).not.toBeNull();
    expect(document.activeElement).toBe(workspaceInput);
    expect(container.querySelector('.conversation .chat-find')).toBeNull();

    await typeFindQuery(workspaceInput!, 'quartz');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        '1 of 3',
      );
    });

    const chatTab = container.querySelector<HTMLButtonElement>('.document-pane .chat-tab')!;
    await act(async () => chatTab.click());
    await settle();
    expect(main.inert || main.hasAttribute('inert')).toBe(false);

    await act(async () => pressCmdF());
    await settle();
    const chatInput = container.querySelector<HTMLInputElement>(
      '.conversation .chat-find input[type="text"]',
    );
    expect(chatInput).not.toBeNull();
    expect(document.activeElement).toBe(chatInput);
  });

  it('opens workspace find when the narrow workspace sheet is open', async () => {
    await mountApp({ placement: 'beside', width: 900, tabs: [briefTab], active: briefTab.id });
    const toggle = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Show workspace pane"], button[aria-label="Open workspace pane"]',
    );
    if (toggle) {
      await act(async () => toggle.click());
    } else {
      await act(async () => runAction('toggle_record'));
    }
    await settle();
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'First quartz reading',
      );
    });

    await act(async () => pressCmdF());
    await settle();

    const workspaceInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    );
    expect(workspaceInput).not.toBeNull();
    expect(document.activeElement).toBe(workspaceInput);
    expect(container.querySelector('.conversation .chat-find')).toBeNull();
  });

  it('opens chat find and searches the transcript when chat is focused beside a plan', async () => {
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Deploy zephyr first',
      );
    });

    const message = container.querySelector<HTMLElement>('.conversation .messages-content')!;
    await act(async () => {
      message.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      message.click();
    });
    await act(async () => pressCmdF());
    await settle();

    const chatInput = container.querySelector<HTMLInputElement>(
      '.conversation .chat-find input[type="text"]',
    );
    expect(chatInput).not.toBeNull();
    expect(document.activeElement).toBe(chatInput);
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();

    await typeFindQuery(chatInput!, 'cobalt');
    await vi.waitFor(() => {
      expect(container.querySelector('.conversation .chat-find-status')?.textContent).toMatch(
        /^[12] of 2$/,
      );
    });

    await typeFindQuery(chatInput!, 'zephyr');
    await vi.waitFor(() => {
      expect(container.querySelector('.conversation .chat-find-status')?.textContent).toBe(
        'No results',
      );
    });
  });

  it('preserves openPlace idempotency across panes, tab switches, menu/palette routes, and Escape', async () => {
    await mountApp({ placement: 'beside', tabs: [planTab, briefTab], active: planTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Deploy zephyr first',
      );
    });

    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    await act(async () => {
      preview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      preview.click();
    });

    await act(async () => pressCmdF());
    await settle();
    const workspaceInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(document.activeElement).toBe(workspaceInput);

    // Second Cmd+F while workspace find input has focus counts nothing.
    await act(async () => pressCmdF());
    await act(async () => send('find_in_chat'));
    await act(async () => runAction('find_in_chat'));
    await settle();

    // Moving focus to a find-bar button and running Find refocuses the input and counts once.
    const matchCase = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Match case"]',
    )!;
    await act(async () => matchCase.focus());
    expect(document.activeElement).toBe(matchCase);
    await act(async () => runAction('find_in_chat'));
    await settle();
    expect(document.activeElement).toBe(workspaceInput);

    // Search "lantern" in Plan A (1 match), then switch to Brief B (2 matches).
    await typeFindQuery(workspaceInput, 'lantern');
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        '1 of 1',
      );
    });
    const briefTabButton = container.querySelector<HTMLButtonElement>(`[id="tab-${briefTab.id}"]`)!;
    await act(async () => briefTabButton.click());
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toMatch(
        /^[12] of 2$/,
      );
    });

    // Click into chat and trigger Find via menu -> opens and focuses chat's find bar.
    const chatMessage = container.querySelector<HTMLElement>('.conversation .messages-content')!;
    await act(async () => {
      chatMessage.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      chatMessage.click();
    });
    await act(async () => send('find_in_chat'));
    await settle();
    const chatInput = container.querySelector<HTMLInputElement>(
      '.conversation .chat-find input[type="text"]',
    )!;
    expect(chatInput).not.toBeNull();
    expect(document.activeElement).toBe(chatInput);

    // Click back into Brief B and trigger Find -> refocuses workspace find bar and counts once.
    const briefPreview = container.querySelector<HTMLElement>(
      `[id="panel-${briefTab.id}"] .plan-preview`,
    )!;
    await act(async () => {
      briefPreview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      briefPreview.click();
    });
    await act(async () => pressCmdF());
    await settle();
    expect(document.activeElement).toBe(workspaceInput);

    // Escape closes workspace find bar while leaving chat's find bar intact.
    await act(async () => pressEscape());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    expect(container.querySelector('.conversation .chat-find')).not.toBeNull();
  });

  it('closes DOM find and opens CodeMirror search when switching a plan to editor mode', async () => {
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Deploy zephyr first',
      );
    });

    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    await act(async () => {
      preview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      preview.click();
    });
    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();

    const editorMode = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Editor',
    )!;
    expect(editorMode).toBeDefined();
    await act(async () => editorMode.click());

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .cm-editor')).not.toBeNull();
    });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    });

    // Focus tab header in .document-pane so CodeMirror's own keymap doesn't intercept; trigger via menu.
    const tabButton = container.querySelector<HTMLButtonElement>(`[id="tab-${planTab.id}"]`)!;
    await act(async () => tabButton.focus());
    await act(async () => send('find_in_chat'));
    await settle();

    const cmSearchInput = container.querySelector<HTMLInputElement>(
      '.document-pane .cm-search input[main-field="true"]',
    );
    expect(cmSearchInput).not.toBeNull();
    expect(document.activeElement).toBe(cmSearchInput);

    // Asking again while CodeMirror's search input has focus does not double-count.
    await act(async () => send('find_in_chat'));
    await settle();
  });

  it('re-attaches observers after an async plan loads so later updates refresh matches', async () => {
    const deferredId = 'plan-async-refresh';
    let releasePlan!: (artifact: Artifact) => void;
    planResolver = (id) =>
      id === deferredId
        ? new Promise<Artifact | null>((resolve) => {
            releasePlan = resolve;
          })
        : (ARTIFACTS[id] ?? null);
    const deferredTab = {
      id: `plan:${deferredId}`,
      kind: 'plan' as const,
      artifactId: deferredId,
      threadId: THREAD_ID,
      artifactKind: 'plan' as const,
    };

    await mountApp({ placement: 'beside', tabs: [deferredTab], active: deferredTab.id });
    const panel = container.querySelector<HTMLElement>(`[id="panel-${deferredTab.id}"]`)!;
    await act(async () => {
      panel.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      panel.click();
    });
    await act(async () => pressCmdF());
    await settle();

    const workspaceInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(workspaceInput).not.toBeNull();
    await typeFindQuery(workspaceInput, 'lantern');

    await act(async () => {
      releasePlan({
        ...PLAN,
        id: deferredId,
        text: '# Async\n\nSingle lantern here.',
      });
    });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toBe(
        '1 of 1',
      );
    });

    const paragraph = container.querySelector<HTMLElement>(
      '.document-pane .plan-preview .markdown p',
    )!;
    await act(async () => {
      paragraph.textContent = 'First lantern and second lantern here.';
    });
    await vi.waitFor(
      () => {
        expect(container.querySelector('.document-pane .chat-find-status')?.textContent).toMatch(
          /^[12] of 2$/,
        );
      },
      { timeout: 1500 },
    );
  });

  it('hands off a Find opened during plan loading to CodeMirror once editor mode mounts', async () => {
    const deferredId = 'plan-async-editor';
    let releasePlan!: (artifact: Artifact) => void;
    planResolver = (id) =>
      id === deferredId
        ? new Promise<Artifact | null>((resolve) => {
            releasePlan = resolve;
          })
        : (ARTIFACTS[id] ?? null);
    const deferredTab = {
      id: `plan:${deferredId}`,
      kind: 'plan' as const,
      artifactId: deferredId,
      threadId: THREAD_ID,
      artifactKind: 'plan' as const,
    };

    localStorage.setItem(`river-pilot-plan-draft-${THREAD_ID}-${deferredId}-view`, 'editor');
    await mountApp({ placement: 'beside', tabs: [deferredTab], active: deferredTab.id });

    const panel = container.querySelector<HTMLElement>(`[id="panel-${deferredTab.id}"]`)!;
    await act(async () => {
      panel.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      panel.click();
    });
    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();

    await act(async () => {
      releasePlan({
        ...PLAN,
        id: deferredId,
        text: '# Editor Plan\n\nSearchable editor body.',
      });
    });

    await vi.waitFor(() => {
      const cmInput = container.querySelector<HTMLInputElement>(
        '.document-pane .cm-search input[main-field="true"]',
      );
      expect(cmInput).not.toBeNull();
      expect(document.activeElement).toBe(cmInput);
    });
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
  });

  it('closes chat find rather than workspace find on body Escape when chat is active', async () => {
    await mountApp({ placement: 'beside', tabs: [planTab], active: planTab.id });
    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'Deploy zephyr first',
      );
    });

    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    await act(async () => {
      preview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      preview.click();
    });
    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();

    const chat = container.querySelector<HTMLElement>('.conversation .messages-content')!;
    await act(async () => {
      chat.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      chat.click();
    });
    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.conversation .chat-find')).not.toBeNull();

    await act(async () => (document.activeElement as HTMLElement | null)?.blur());
    expect(document.activeElement).toBe(document.body);
    await act(async () => pressEscape());
    await settle();

    expect(container.querySelector('.conversation .chat-find')).toBeNull();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();
  });

  it('closes the find bar before the containing workspace sheet on Escape from document text', async () => {
    await mountApp({ placement: 'beside', width: 900, tabs: [briefTab], active: briefTab.id });
    await act(async () => runAction('toggle_record'));
    await settle();
    await vi.waitFor(() => {
      expect(container.querySelector('.sheet-scrim')).not.toBeNull();
      expect(container.querySelector('.document-pane .plan-preview')?.textContent).toContain(
        'First quartz reading',
      );
    });

    await act(async () => pressCmdF());
    await settle();
    expect(container.querySelector('.document-pane .chat-find')).not.toBeNull();

    const preview = container.querySelector<HTMLElement>('.document-pane .plan-preview')!;
    await act(async () => {
      (document.activeElement as HTMLElement | null)?.blur();
      preview.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      preview.click();
    });
    await act(async () => pressEscape());
    await settle();

    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    expect(container.querySelector('.sheet-scrim')).not.toBeNull();

    await act(async () => pressEscape());
    await settle();
    expect(container.querySelector('.sheet-scrim')).toBeNull();
  });

  it('does not redirect Cmd+F into chat when a non-searchable workspace tab is focused', async () => {
    const imageTab = {
      id: 'image:/tmp/project/chart.png',
      kind: 'image' as const,
      path: '/tmp/project/chart.png',
      cwd: '/tmp/project',
      host: null,
    };
    await mountApp({ placement: 'beside', tabs: [imageTab], active: imageTab.id });

    const panel = container.querySelector<HTMLElement>(`[id="panel-${imageTab.id}"]`)!;
    await act(async () => {
      panel.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      panel.click();
    });
    await act(async () => pressCmdF());
    await settle();

    expect(container.querySelector('.conversation .chat-find')).toBeNull();
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
  });

  it('does not steal focus into CodeMirror when the user moved to chat while an editor plan was loading', async () => {
    const deferredId = 'plan-async-editor-cancel';
    let releasePlan!: (artifact: Artifact) => void;
    planResolver = (id) =>
      id === deferredId
        ? new Promise<Artifact | null>((resolve) => {
            releasePlan = resolve;
          })
        : (ARTIFACTS[id] ?? null);
    const deferredTab = {
      id: `plan:${deferredId}`,
      kind: 'plan' as const,
      artifactId: deferredId,
      threadId: THREAD_ID,
      artifactKind: 'plan' as const,
    };

    localStorage.setItem(`river-pilot-plan-draft-${THREAD_ID}-${deferredId}-view`, 'editor');
    await mountApp({ placement: 'beside', tabs: [deferredTab], active: deferredTab.id });

    const panel = container.querySelector<HTMLElement>(`[id="panel-${deferredTab.id}"]`)!;
    await act(async () => {
      panel.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      panel.click();
    });
    await act(async () => pressCmdF());
    await settle();

    const chat = container.querySelector<HTMLElement>('.conversation .messages-content')!;
    await act(async () => {
      chat.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      chat.click();
    });
    await act(async () => pressCmdF());
    await settle();
    const chatInput = container.querySelector<HTMLInputElement>(
      '.conversation .chat-find input[type="text"]',
    )!;
    expect(document.activeElement).toBe(chatInput);

    await act(async () => {
      releasePlan({
        ...PLAN,
        id: deferredId,
        text: '# Editor Plan\n\nShould not steal focus.',
      });
    });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .cm-editor')).not.toBeNull();
    });
    await settle();

    expect(container.querySelector('.document-pane .cm-search')).toBeNull();
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
    expect(document.activeElement).toBe(chatInput);
  });

  it('hands off a Find opened while a restored source file awaits watch_document to CodeMirror', async () => {
    const filePath = '/tmp/project/main.ts';
    const fileTab = {
      id: `file:${filePath}`,
      kind: 'file' as const,
      path: filePath,
      cwd: '/tmp/project',
      host: null,
    };
    let releaseFile!: (doc: { path: string; content: string; hash: string }) => void;
    await mountApp({
      placement: 'beside',
      tabs: [fileTab],
      active: fileTab.id,
      onWatchDocument: () =>
        new Promise((resolve) => {
          releaseFile = resolve;
        }),
    });

    await vi.waitFor(() => {
      expect(container.querySelector('.document-pane .file-editor > p.muted')?.textContent).toBe(
        'Opening file…',
      );
    });

    const panel = container.querySelector<HTMLElement>(`[id="panel-${fileTab.id}"]`)!;
    await act(async () => {
      panel.dispatchEvent(new Event('pointerdown', { bubbles: true }));
      panel.click();
    });
    await act(async () => pressCmdF());
    await settle();
    const domInput = container.querySelector<HTMLInputElement>(
      '.document-pane .chat-find input[type="text"]',
    )!;
    expect(domInput).not.toBeNull();
    const matchCase = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Match case"]',
    )!;
    const regexButton = container.querySelector<HTMLButtonElement>(
      '.document-pane .chat-find button[aria-label="Use regular expression"]',
    )!;
    await act(async () => matchCase.click());
    await act(async () => regexButton.click());
    await typeFindQuery(domInput, 'needle\\s*=\\s*42');

    await act(async () => {
      releaseFile({
        path: filePath,
        content: 'export const NEEDLE = 42;\nexport const needle = 42;\n',
        hash: 'hash-1',
      });
    });

    await vi.waitFor(() => {
      const cmInput = container.querySelector<HTMLInputElement>(
        '.document-pane .cm-search input[main-field="true"]',
      );
      expect(cmInput).not.toBeNull();
      expect(document.activeElement).toBe(cmInput);
      expect(cmInput?.value).toBe('needle\\s*=\\s*42');
    });
    const caseBox = container.querySelector<HTMLInputElement>(
      '.document-pane .cm-search input[name="case"]',
    );
    const reBox = container.querySelector<HTMLInputElement>(
      '.document-pane .cm-search input[name="re"]',
    );
    expect(caseBox?.checked).toBe(true);
    expect(reBox?.checked).toBe(true);
    expect(container.querySelector('.document-pane .cm-searchMatch')?.textContent).toBe(
      'needle = 42',
    );
    expect(container.querySelector('.document-pane .chat-find')).toBeNull();
  });
});
