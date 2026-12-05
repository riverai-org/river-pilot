// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { resetBriefStateForTest } from '../src/briefState';
import { loadCompose } from '../src/compose';
import { parseMarkdownTree } from '../src/markdownTree';
import { defaultConfig, type Artifact, type Config, type Thread } from '../src/types';
import { paneStart, type PanePlacement } from '../src/workspacePane';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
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

const CHIEF_ID = 'thread-chief';
const WORKER_ID = 'thread-worker';
const BRIEF_ID = 'brief-morning';

const BRIEF: Artifact = {
  id: BRIEF_ID,
  threadId: WORKER_ID,
  kind: 'brief',
  title: 'Morning brief',
  summary: 'Cluster status',
  text: '# Morning\n\nAll nodes healthy.',
  revision: 1,
  at: '2026-12-04T18:05:00Z',
  unread: false,
  archived: false,
};

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  isLinkError: () => false,
  workflow: vi.fn(async (_threadId: string, method: string, input?: Record<string, unknown>) => {
    if (method === 'plans') return { plans: [BRIEF] };
    if (method === 'plan') return String(input?.id ?? '') === BRIEF_ID ? BRIEF : null;
    if (method === 'details') return { workspaces: [], documents: [], milestones: [], prs: [] };
    if (method === 'pr_index') return { prs: [] };
    if (method === 'set_brief_state') return {};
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
vi.mock('../src/PlanEditor', () => ({
  default: ({ initialValue, onChange }: { initialValue: string; onChange(text: string): void }) => (
    <textarea
      aria-label="Brief source"
      defaultValue={initialValue}
      onChange={(event) => onChange(event.target.value)}
    />
  ),
}));

const config: Config = {
  ...defaultConfig,
  defaultWorkspace: '/tmp/project',
};

const chief: Thread = {
  id: CHIEF_ID,
  title: 'Chief of Staff',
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
  lastUsedAt: '2026-12-04T18:00:00Z',
};

// Off-screen owner thread has a pending `document: 'plans'` that must NOT cover or replace
// the owner-chat jump / open brief.
const worker: Thread = {
  ...chief,
  id: WORKER_ID,
  title: 'Kernel Bench',
  position: 1,
  document: 'plans',
  lastUsedAt: '2026-12-04T17:00:00Z',
};

let container: HTMLDivElement;
let root: Root;

async function flush(times = 6) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function mountApp(placement: PanePlacement, tabMode: 'in-place' | 'standalone' = 'in-place') {
  Object.defineProperty(window, 'innerWidth', { value: 1400, configurable: true });
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  paneStart.set(placement);
  localStorage.setItem('river-pilot-selected', CHIEF_ID);
  localStorage.setItem('river-pilot-pane-shown', 'shown');
  localStorage.setItem(`river-pilot-pane-right-${CHIEF_ID}`, 'shown');
  const briefTab =
    tabMode === 'in-place'
      ? {
          id: 'briefs',
          kind: 'briefs' as const,
          briefId: BRIEF_ID,
          briefThreadId: WORKER_ID,
        }
      : {
          id: `plan:${BRIEF_ID}`,
          kind: 'plan' as const,
          artifactId: BRIEF_ID,
          threadId: WORKER_ID,
          artifactKind: 'brief' as const,
        };
  localStorage.setItem(
    `river-pilot-workspace-${CHIEF_ID}`,
    JSON.stringify({
      tabs: [briefTab],
      active: briefTab.id,
      document: '',
    }),
  );
  sessionStorage.setItem(
    'river-pilot-navigation',
    JSON.stringify({
      back: [],
      current: {
        location: {
          thread: CHIEF_ID,
          document: briefTab,
        },
        title: tabMode === 'in-place' ? 'Briefs' : BRIEF.title,
      },
      forward: [],
    }),
  );
  native.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'rows') {
      return {
        entries: [
          {
            tbl: 'threads',
            key: chief.id,
            thread: chief.id,
            seq: 1,
            row: { id: chief.id, body: chief },
          },
          {
            tbl: 'threads',
            key: worker.id,
            thread: worker.id,
            seq: 2,
            row: { id: worker.id, body: worker },
          },
        ],
        through: 2,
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
    if (command === 'transcript_page') {
      const id = String(args?.threadId ?? '');
      return {
        threadId: id,
        items: [
          {
            id: `msg-${id}`,
            threadId: id,
            seq: 1,
            kind: 'user',
            text: id === WORKER_ID ? 'Worker conversation marker' : 'Chief conversation marker',
            at: '2026-12-04T18:00:00Z',
          },
        ],
        before: null,
      };
    }
    if (command === 'attach_host') return '';
    if (command === 'simulator_available') return false;
    return undefined;
  });

  await act(async () => {
    root.render(<App />);
  });
  await vi.waitFor(() => {
    expect(container.querySelector('.brief-bar-owner')?.textContent).toContain('Kernel Bench');
  });
  await flush();
}

describe('owner-chat jump from BriefBar through App', () => {
  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        disconnect() {}
      },
    );
    vi.stubGlobal('matchMedia', () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
    }));
    Element.prototype.scrollIntoView = vi.fn();
    localStorage.clear();
    sessionStorage.clear();
    resetBriefStateForTest();
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.unstubAllGlobals();
  });

  it('in takeover mode reveals the owner chat without pending thread.document covering it while keeping the brief tab open', async () => {
    await mountApp('takeover');
    const ownerButton = container.querySelector<HTMLButtonElement>('.brief-bar-owner')!;

    await act(async () => {
      ownerButton.click();
    });
    await vi.waitFor(() => {
      expect(container.querySelector('.conversation')?.textContent).toContain(
        'Worker conversation marker',
      );
    });
    await flush();

    // Owner chat is visible and NOT covered by takeover workspace or `plans`.
    const chat = container.querySelector<HTMLElement>('.conversation')!;
    expect(chat.hasAttribute('inert')).toBe(false);
    expect(container.querySelector('.workspace-panel:not([hidden]) .plan-index')).toBeNull();

    // The open brief is preserved in the owner thread's saved workspace (and its document is marked seen).
    const saved = JSON.parse(localStorage.getItem(`river-pilot-workspace-${WORKER_ID}`)!) as {
      tabs: Array<{ kind: string; briefId?: string }>;
      document: string;
    };
    expect(saved.tabs).toContainEqual(
      expect.objectContaining({ kind: 'briefs', briefId: BRIEF_ID }),
    );
    expect(saved.document).toBe('plans');
  });

  it('in wide beside mode switches chat to the owner while keeping the brief visible and lets Back to briefs stay on the list despite pending thread.document', async () => {
    await mountApp('beside');
    const ownerButton = container.querySelector<HTMLButtonElement>('.brief-bar-owner')!;

    await act(async () => {
      ownerButton.click();
    });
    await vi.waitFor(() => {
      expect(container.querySelector('.conversation')?.textContent).toContain(
        'Worker conversation marker',
      );
    });
    await flush();

    // The brief remains visible in the right workspace pane (not replaced by `plans`).
    expect(container.querySelector('.workspace-panel:not([hidden]) .brief-bar')).not.toBeNull();
    expect(container.querySelector('.workspace-panel:not([hidden])')?.textContent).toContain(
      'All nodes healthy.',
    );

    // Clicking Back to briefs must show the Briefs list and NOT be hijacked by worker's older `plans` document.
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Back to briefs"]')!
        .click();
    });
    await flush();
    expect(
      container.querySelector('.workspace-panel:not([hidden]) .brief-list:not([hidden])'),
    ).not.toBeNull();
    expect(container.querySelector('.workspace-panel:not([hidden]) .plan-index')).toBeNull();
  });

  it.each(['in-place', 'standalone'] as const)(
    'flushes unsaved source-editor edits before jumping to the owner within 250 ms (%s brief)',
    async (tabMode) => {
      const draftKey = `river-pilot-plan-draft-${WORKER_ID}-${BRIEF_ID}`;
      localStorage.setItem(`${draftKey}-view`, 'editor');
      await mountApp('beside', tabMode);

      const sourceInput = container.querySelector<HTMLTextAreaElement>(
        '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
      )!;
      expect(sourceInput.value).toContain('All nodes healthy.');

      vi.useFakeTimers();
      try {
        const setter = Object.getOwnPropertyDescriptor(
          HTMLTextAreaElement.prototype,
          'value',
        )!.set!;
        act(() => {
          setter.call(sourceInput, `# Morning\n\nUnsaved ${tabMode} edit before 250ms`);
          sourceInput.dispatchEvent(new Event('input', { bubbles: true }));
        });
        // Debounce has not fired yet.
        expect(localStorage.getItem(draftKey)).toBeNull();

        await act(async () => {
          container.querySelector<HTMLButtonElement>('.brief-bar-owner')!.click();
        });
      } finally {
        vi.useRealTimers();
      }

      await vi.waitFor(() => {
        expect(container.querySelector('.conversation')?.textContent).toContain(
          'Worker conversation marker',
        );
      });
      await flush();

      const remountedInput = container.querySelector<HTMLTextAreaElement>(
        '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
      )!;
      expect(remountedInput.value).toBe(`# Morning\n\nUnsaved ${tabMode} edit before 250ms`);
    },
  );

  it('flushes pending source edits on native popstate Back when both inline and standalone brief views are open', async () => {
    const draftKey = `river-pilot-plan-draft-${WORKER_ID}-${BRIEF_ID}`;
    localStorage.setItem(`${draftKey}-view`, 'editor');
    Object.defineProperty(window, 'innerWidth', { value: 1400, configurable: true });
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    paneStart.set('beside');
    localStorage.setItem('river-pilot-selected', CHIEF_ID);
    localStorage.setItem('river-pilot-pane-shown', 'shown');
    localStorage.setItem(`river-pilot-pane-right-${CHIEF_ID}`, 'shown');

    const briefsListTab = { id: 'briefs', kind: 'briefs' as const };
    const inlineBriefTab = {
      id: 'briefs',
      kind: 'briefs' as const,
      briefId: BRIEF_ID,
      briefThreadId: WORKER_ID,
    };
    const standaloneBriefTab = {
      id: `plan:${BRIEF_ID}`,
      kind: 'plan' as const,
      artifactId: BRIEF_ID,
      threadId: WORKER_ID,
      artifactKind: 'brief' as const,
    };
    localStorage.setItem(
      `river-pilot-workspace-${CHIEF_ID}`,
      JSON.stringify({
        tabs: [standaloneBriefTab, inlineBriefTab],
        active: 'briefs',
        document: '',
      }),
    );
    // Seed browser history and navigation state so index 0 is the Briefs list and index 1 is the inline brief.
    window.history.replaceState({ riverPilot: 1 }, '');
    sessionStorage.setItem(
      'river-pilot-navigation',
      JSON.stringify({
        base: 0,
        back: [{ location: { thread: CHIEF_ID, document: briefsListTab }, title: 'Briefs' }],
        current: { location: { thread: CHIEF_ID, document: inlineBriefTab }, title: 'Briefs' },
        forward: [],
      }),
    );
    native.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'rows') {
        return {
          entries: [
            {
              tbl: 'threads',
              key: chief.id,
              thread: chief.id,
              seq: 1,
              row: { id: chief.id, body: chief },
            },
            {
              tbl: 'threads',
              key: worker.id,
              thread: worker.id,
              seq: 2,
              row: { id: worker.id, body: worker },
            },
          ],
          through: 2,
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
      if (command === 'transcript_page') {
        const id = String(args?.threadId ?? '');
        return {
          threadId: id,
          items: [
            {
              id: `msg-${id}`,
              threadId: id,
              seq: 1,
              kind: 'user',
              text: 'Chief conversation marker',
              at: '2026-12-04T18:00:00Z',
            },
          ],
          before: null,
        };
      }
      if (command === 'attach_host') return '';
      if (command === 'simulator_available') return false;
      return undefined;
    });

    await act(async () => {
      root.render(<App />);
    });
    await vi.waitFor(() => {
      expect(
        container.querySelector(
          '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
        ),
      ).not.toBeNull();
    });
    await flush();

    // Edit inline within the 250 ms debounce window, then trigger native mouse/swipe Back (`popstate`).
    const inlineInput = container.querySelector<HTMLTextAreaElement>(
      '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
    )!;
    vi.useFakeTimers();
    try {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      act(() => {
        setter.call(inlineInput, '# Morning\n\nNative popstate edit before 250ms');
        inlineInput.dispatchEvent(new Event('input', { bubbles: true }));
      });
      expect(localStorage.getItem(draftKey)).toBeNull();

      await act(async () => {
        window.dispatchEvent(new PopStateEvent('popstate', { state: { riverPilot: 0 } }));
      });
    } finally {
      vi.useRealTimers();
    }
    await flush();

    // Native Back returned to Briefs list, remounting the hidden standalone tab's PlanPane:
    // the flushed draft must survive in storage and appear when switching to the standalone tab.
    expect(localStorage.getItem(draftKey)).toContain('Native popstate edit before 250ms');
    await act(async () => {
      document.getElementById(`tab-plan:${BRIEF_ID}`)!.click();
    });
    await flush();
    const standaloneInput = container.querySelector<HTMLTextAreaElement>(
      '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
    )!;
    expect(standaloneInput.value).toBe('# Morning\n\nNative popstate edit before 250ms');
  });

  it('focuses the composer only after removing inert on Link to chat in takeover mode and supports immediate Cmd+Z undo', async () => {
    Object.defineProperty(window, 'innerWidth', { value: 1400, configurable: true });
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    paneStart.set('takeover');
    localStorage.setItem('river-pilot-selected', CHIEF_ID);
    localStorage.setItem('river-pilot-pane-shown', 'shown');
    localStorage.setItem(`river-pilot-pane-right-${CHIEF_ID}`, 'shown');
    localStorage.setItem(
      `river-pilot-workspace-${CHIEF_ID}`,
      JSON.stringify({
        tabs: [
          {
            id: 'briefs',
            kind: 'briefs',
            briefId: BRIEF_ID,
            briefThreadId: WORKER_ID,
          },
        ],
        active: 'briefs',
        document: '',
      }),
    );
    sessionStorage.setItem(
      'river-pilot-navigation',
      JSON.stringify({
        base: 0,
        back: [],
        current: {
          location: {
            thread: CHIEF_ID,
            document: {
              id: 'briefs',
              kind: 'briefs',
              briefId: BRIEF_ID,
              briefThreadId: WORKER_ID,
            },
          },
          title: 'Briefs',
        },
        forward: [],
      }),
    );
    native.invoke.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === 'rows') {
        return {
          entries: [
            {
              tbl: 'threads',
              key: chief.id,
              thread: chief.id,
              seq: 1,
              row: { id: chief.id, body: chief },
            },
            {
              tbl: 'threads',
              key: worker.id,
              thread: worker.id,
              seq: 2,
              row: { id: worker.id, body: worker },
            },
          ],
          through: 2,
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
      if (command === 'transcript_page') {
        const id = String(args?.threadId ?? '');
        return {
          threadId: id,
          items: [
            {
              id: `msg-${id}`,
              threadId: id,
              seq: 1,
              kind: 'user',
              text: 'Chief conversation marker',
              at: '2026-12-04T18:00:00Z',
            },
          ],
          before: null,
        };
      }
      if (command === 'launch_committed') return true;
      if (command === 'compose_load') return { drafts: [], pending: [], answers: [] };
      if (command === 'attach_host') return '';
      if (command === 'simulator_available') return false;
      return undefined;
    });
    await loadCompose();

    await act(async () => {
      root.render(<App />);
    });
    await vi.waitFor(() => {
      expect(
        container.querySelector('.brief-bar button[aria-label="Link to chat"]'),
      ).not.toBeNull();
    });
    await flush();

    const composer = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Message"]',
    )!;
    expect(composer).not.toBeNull();
    // In takeover mode while viewing the brief, the conversation pane is covered and marked `inert`.
    expect(composer.closest('[inert]')).not.toBeNull();

    // Enforce real browser `inert` focus rejection on the composer in jsdom.
    const nativeFocus = HTMLElement.prototype.focus;
    let focusedWhileInert: boolean | null = null;
    const focusSpy = vi.spyOn(composer, 'focus').mockImplementation(function (
      this: HTMLTextAreaElement,
      options?: FocusOptions,
    ) {
      focusedWhileInert = this.closest('[inert]') !== null;
      if (focusedWhileInert) return;
      nativeFocus.call(this, options);
    });

    const linkButton = container.querySelector<HTMLButtonElement>(
      '.brief-bar button[aria-label="Link to chat"]',
    )!;
    await act(async () => {
      linkButton.click();
    });
    await flush();
    focusSpy.mockRestore();

    expect(focusedWhileInert).toBe(false);
    expect(composer.closest('[inert]')).toBeNull();
    expect(document.activeElement).toBe(composer);
    expect(composer.value).toBe('Morning brief ');

    // Immediate Cmd+Z on the focused composer reverts the inserted brief reference cleanly.
    await act(async () => {
      document.activeElement!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'z', metaKey: true, bubbles: true, cancelable: true }),
      );
    });
    await flush();
    expect(composer.value).toBe('');
  });
});
