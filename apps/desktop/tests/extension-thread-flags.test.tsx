// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ExtensionMetadata, FrontendExtension } from '../src/extensions';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const mockExtensions = vi.hoisted<FrontendExtension[]>(() => [
  {
    id: 'test-ext',
    label: 'Test Extension',
    threadFlags: [
      {
        id: 'private',
        label: 'Private thread',
        toggleOnLabel: 'Mark as private',
        toggleOffLabel: 'Remove private mark',
        tooltip: 'Private · no trace',
        newThreadLabel: 'Private thread (no trace)',
        requiredCapability: 'private-threads',
        icon: {
          viewBox: '0 0 16 16',
          paths: ['M4 7h8v7H4z'],
        },
      },
    ],
    threadBadges: (thread) => {
      if (!thread.publication) return [];
      const name = thread.publication.name?.trim();
      return [
        {
          id: 'published',
          label: 'Published',
          tooltip: name ? `Published · ${name}` : 'Published',
          icon: {
            viewBox: '0 0 16 16',
            paths: ['M8 6.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3Z'],
          },
        },
      ];
    },
  },
]);

vi.mock('@river-pilot-extensions', () => ({
  registeredExtensions: mockExtensions,
}));

const tauriMocks = vi.hoisted(() => ({
  invoke: vi.fn(async (command: string, args?: unknown): Promise<unknown> => {
    if (command === 'workflow') {
      const { operation } = args as { operation: string };
      if (operation === 'projects') return [{ root: '/repo', name: 'repo' }];
      if (operation === 'worktrees')
        return [{ path: '/repo', branch: 'main', primary: true }];
      if (operation === 'worktree_defaults')
        return { branch: 'feat/test', destination: '/worktrees/test' };
      if (operation === 'import_candidates') return [];
      if (operation === 'create') {
        const { threadId, input } = args as {
          threadId: string;
          input: { title: string; cwd: string; flags?: string[] };
        };
        return {
          id: threadId,
          title: input.title,
          cwd: input.cwd,
          model: 'm',
          effort: 'high',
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
          flags: input.flags,
        };
      }
    }
    return null;
  }),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: tauriMocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn(async () => null) }));

import { InstantTooltip } from '../src/InstantTooltip';
import { NewThread } from '../src/NewThread';
import {
  beginFlagChange,
  confirmFlagChange,
  failFlagChange,
  FlagChangeFailed,
  oneSendAtATime,
  submit,
} from '../src/outbox';
import { applyIntent, pendingThreadFlags, revertIntent, type Intent } from '../src/state';
import {
  DELEGATE_TOOLTIP,
  DelegateMark,
  ThreadBadgeMarks,
  ThreadFlagMarks,
  ThreadLabel,
} from '../src/ThreadLabel';
import { runThreadAction, threadMenuGroups, type ThreadMenuHost } from '../src/threadMenu';
import { ThreadTooltip } from '../src/ThreadTooltip';
import { defaultConfig, type Snapshot, type Thread } from '../src/types';

function makeThread(id: string, patch: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: '/repo',
    model: 'm',
    effort: 'high',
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
    ...patch,
  };
}

function makeMenuHost(patch: Partial<ThreadMenuHost> = {}): ThreadMenuHost {
  return {
    config: defaultConfig,
    activity: false,
    threads: [],
    lostCreates: new Set(),
    closable: new Set(),
    forking: false,
    waits: () => new AbortController().signal,
    closeMenu: vi.fn(),
    commit: vi.fn(),
    fail: vi.fn(),
    discardCreated: vi.fn(),
    toggleUnread: vi.fn(),
    closeSplitPane: vi.fn(),
    openSideBySide: vi.fn(),
    rename: vi.fn(),
    place: vi.fn(async () => {}),
    finish: vi.fn(async () => {}),
    pickForkHost: vi.fn(async () => {}),
    openLinkedThread: vi.fn(),
    openDocument: vi.fn(),
    sleep: vi.fn(),
    subthreadHistory: vi.fn(),
    moveUnder: vi.fn(async () => {}),
    createWarp: vi.fn(),
    copyReference: vi.fn(async () => {}),
    changeWorkspace: vi.fn(),
    kill: vi.fn(),
    closeThread: vi.fn(),
    retire: vi.fn(async () => {}),
    remove: vi.fn(),
    ...patch,
  };
}

const readyMetadata: ExtensionMetadata = {
  flavor: { id: 'test', productName: 'Test' },
  modules: [
    {
      id: 'test-ext',
      label: 'Test Extension',
      version: '0.1.0',
      capabilities: ['private-threads'],
    },
  ],
};

const unreadyMetadata: ExtensionMetadata = {
  flavor: { id: 'test', productName: 'Test' },
  modules: [{ id: 'test-ext', label: 'Test Extension', version: '0.1.0', capabilities: [] }],
};

let root: Root | undefined;
let container: HTMLDivElement | undefined;

afterEach(() => {
  if (root) {
    act(() => root!.unmount());
    root = undefined;
  }
  container?.remove();
  container = undefined;
  localStorage.clear();
  tauriMocks.invoke.mockClear();
});

describe('extension thread flags', () => {
  it('renders sidebar badge, header badge, and tooltip alongside DelegateMark', () => {
    const thread = makeThread('t1', {
      title: 'Sensitive review',
      delegate: true,
      flags: ['private'],
    });
    const sidebarHtml = renderToStaticMarkup(<ThreadLabel thread={thread} />);
    const div = document.createElement('div');
    div.innerHTML = sidebarHtml;
    expect(
      [...div.querySelectorAll('svg')].map((svg) => svg.getAttribute('aria-label')),
    ).toEqual(['Acts for you', 'Private thread']);
    expect(div.querySelector('.thread-flag-mark')?.getAttribute('width')).toBe('12');

    const headerHtml = renderToStaticMarkup(
      <ThreadFlagMarks flags={thread.flags} size={14} className="title-flag-mark" />,
    );
    div.innerHTML = headerHtml;
    const headerIcon = div.querySelector('.title-flag-mark');
    expect(headerIcon?.getAttribute('aria-label')).toBe('Private thread');
    expect(headerIcon?.getAttribute('width')).toBe('14');

    const tooltipHtml = renderToStaticMarkup(<ThreadTooltip thread={thread} status="Idle" />);
    div.innerHTML = tooltipHtml;
    const lines = [...div.querySelectorAll('[role="tooltip"] > div')].map((el) => el.textContent);
    expect(lines).toEqual(expect.arrayContaining(['Acts for you', 'Private · no trace']));
  });

  it('gates thread menu toggle by capability while always allowing removal on flagged threads', () => {
    const plain = makeThread('plain');
    const flagged = makeThread('flagged', { flags: ['private'] });
    const commit = vi.fn();

    const hiddenGroups = threadMenuGroups({
      ...makeMenuHost({ extensionMetadata: unreadyMetadata, commit }),
      thread: plain,
      canDelete: true,
    });
    expect(
      hiddenGroups.flatMap((g) => g.items).some((item) => item.id === 'flag:private'),
    ).toBe(false);

    const readyTarget = {
      ...makeMenuHost({ extensionMetadata: readyMetadata, commit }),
      thread: plain,
      canDelete: true,
    };
    const runGroup = threadMenuGroups(readyTarget).find((g) => g.group === 'run');
    const ids = runGroup?.items.map((item) => item.id) ?? [];
    expect(ids.indexOf('flag:private')).toBe(ids.indexOf('delegate') + 1);
    runThreadAction('flag:private', readyTarget);
    expect(commit).toHaveBeenCalledWith({
      action: 'set_flag',
      id: 'plain',
      flag: 'private',
      enabled: true,
    });

    // Even when capability is absent, an already-flagged thread shows "Remove private mark".
    commit.mockClear();
    const flaggedTarget = {
      ...makeMenuHost({ extensionMetadata: unreadyMetadata, commit }),
      thread: flagged,
      canDelete: true,
    };
    const flaggedItem = threadMenuGroups(flaggedTarget)
      .flatMap((g) => g.items)
      .find((item) => item.id === 'flag:private');
    expect(flaggedItem).toBeDefined();
    expect(
      flaggedItem && 'label' in flaggedItem && typeof flaggedItem.label === 'function'
        ? flaggedItem.label(flaggedTarget)
        : undefined,
    ).toBe('Remove private mark');
    runThreadAction('flag:private', flaggedTarget);
    expect(commit).toHaveBeenCalledWith({
      action: 'set_flag',
      id: 'flagged',
      flag: 'private',
      enabled: false,
    });
  });

  it('optimistically applies and reverts set_flag intents in state', () => {
    const base = makeThread('t1');
    const snap = {
      threads: [base],
      warps: [],
      items: [],
      alerts: {},
    } as unknown as Snapshot;
    const enable = { action: 'set_flag', id: 't1', flag: 'private', enabled: true } as const;
    const enabled = applyIntent(snap, enable);
    expect(enabled.threads[0].flags).toEqual(['private']);

    const intent: Intent = {
      id: 'cmd-1',
      threadId: 't1',
      action: enable,
      at: 1,
      before: { flags: undefined },
    };
    const reverted = revertIntent(enabled, intent, intent.before);
    expect(reverted.threads[0].flags).toBeUndefined();
  });

  it('offers the flag checkbox in NewThread when capable and sends flags on create', async () => {
    const created = vi.fn();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    // Without capability, checkbox is hidden.
    await act(async () => {
      root!.render(
        <NewThread
          close={() => {}}
          created={created}
          threads={[]}
          warps={[]}
          defaultWorkspace="/repo"
          model="m"
          effort="high"
          config={defaultConfig}
          extensionMetadata={unreadyMetadata}
        />,
      );
    });
    expect(container.querySelector('input[aria-label="Private thread (no trace)"]')).toBeNull();

    // With capability, checkbox appears and submits flags: ['private'].
    await act(async () => {
      root!.render(
        <NewThread
          close={() => {}}
          created={created}
          threads={[]}
          warps={[]}
          defaultWorkspace="/repo"
          model="m"
          effort="high"
          config={defaultConfig}
          extensionMetadata={readyMetadata}
        />,
      );
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 300));
    });

    const titleInput = container.querySelector<HTMLInputElement>('input[aria-label="Thread name"]')!;
    const checkbox = container.querySelector<HTMLInputElement>(
      'input[aria-label="Private thread (no trace)"]',
    )!;
    expect(checkbox).not.toBeNull();

    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(titleInput, 'Private task');
      titleInput.dispatchEvent(new Event('input', { bubbles: true }));
      checkbox.click();
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 300));
    });

    const form = container.querySelector('form')!;
    await act(async () => {
      form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });

    const createCall = tauriMocks.invoke.mock.calls.find(
      ([cmd, args]) => cmd === 'workflow' && (args as { operation?: string }).operation === 'create',
    );
    expect(createCall).toBeDefined();
    expect((createCall![1] as { input: { flags?: string[] } }).input.flags).toEqual(['private']);
    expect(created).toHaveBeenCalledWith(expect.objectContaining({ flags: ['private'] }));
  });

  it('renders extension thread badges when publication is set and omits them when null', () => {
    const published = makeThread('pub-1', {
      title: 'Support Desk',
      publication: { name: 'support-bot', description: 'Answers questions', instructions: '' },
    });
    const unnamed = makeThread('pub-2', {
      title: 'Unnamed',
      publication: { name: '', description: '', instructions: '' },
    });
    const plain = makeThread('plain-1', {
      title: 'Ordinary',
      publication: null,
    });

    const div = document.createElement('div');
    div.innerHTML = renderToStaticMarkup(<ThreadLabel thread={published} />);
    const sidebarBadge = div.querySelector('svg[aria-label="Published"]');
    expect(sidebarBadge?.getAttribute('width')).toBe('12');
    expect(sidebarBadge?.getAttribute('data-tooltip')).toBe('Published · support-bot');

    div.innerHTML = renderToStaticMarkup(
      <ThreadBadgeMarks thread={published} size={14} className="title-flag-mark" focusable />,
    );
    const headerBadge = div.querySelector('svg[aria-label="Published"]');
    expect(headerBadge?.getAttribute('width')).toBe('14');
    expect(headerBadge?.getAttribute('data-tooltip')).toBe('Published · support-bot');

    div.innerHTML = renderToStaticMarkup(<ThreadLabel thread={unnamed} />);
    expect(div.querySelector('svg[aria-label="Published"]')?.getAttribute('data-tooltip')).toBe(
      'Published',
    );

    div.innerHTML = renderToStaticMarkup(<ThreadTooltip thread={published} status="Idle" />);
    const lines = [...div.querySelectorAll('[role="tooltip"] > div')].map((el) => el.textContent);
    expect(lines).toContain('Published · support-bot');

    div.innerHTML = renderToStaticMarkup(<ThreadLabel thread={plain} />);
    expect(div.querySelector('svg[aria-label="Published"]')).toBeNull();
    div.innerHTML = renderToStaticMarkup(
      <ThreadBadgeMarks thread={plain} size={14} className="title-flag-mark" />,
    );
    expect(div.querySelector('svg')).toBeNull();
  });

  it('shows InstantTooltip on hover and hides on leave for DelegateMark, flag, and extension badges in sidebar and header', async () => {
    let open = false;
    Object.assign(HTMLElement.prototype, {
      showPopover(this: HTMLElement) {
        open = true;
        this.dataset.popoverOpen = 'true';
      },
      hidePopover(this: HTMLElement) {
        open = false;
        delete this.dataset.popoverOpen;
      },
    });
    try {
      const thread = makeThread('t-badges', {
        title: 'All Badges',
        delegate: true,
        flags: ['private'],
        publication: { name: 'ops-agent', description: '', instructions: '' },
      });
      container = document.createElement('div');
      document.body.appendChild(container);
      root = createRoot(container);

      await act(async () => {
        root!.render(
          <>
            <div className="sidebar">
              <ThreadLabel thread={thread} />
            </div>
            <div className="title-thread">
              <DelegateMark
                size={14}
                className="title-delegate"
                label="Acts for you"
                tooltip={DELEGATE_TOOLTIP}
                focusable
              />
              <ThreadFlagMarks flags={thread.flags} size={14} className="title-flag-mark" focusable />
              <ThreadBadgeMarks thread={thread} size={14} className="title-flag-mark" focusable />
              <h1>{thread.title}</h1>
            </div>
            <div className="outside">Outside</div>
            <InstantTooltip />
          </>,
        );
      });

      const tooltip = document.getElementById('instant-tooltip')!;
      const outside = container.querySelector<HTMLElement>('.outside')!;

      const cases: [string, string, string][] = [
        ['.sidebar svg[aria-label="Acts for you"]', DELEGATE_TOOLTIP, 'sidebar DelegateMark'],
        ['.sidebar svg[aria-label="Private thread"]', 'Private · no trace', 'sidebar Private'],
        ['.sidebar svg[aria-label="Published"]', 'Published · ops-agent', 'sidebar Published'],
        [
          '.title-thread svg[aria-label="Acts for you"]',
          DELEGATE_TOOLTIP,
          'header DelegateMark',
        ],
        [
          '.title-thread svg[aria-label="Private thread"]',
          'Private · no trace',
          'header Private',
        ],
        [
          '.title-thread svg[aria-label="Published"]',
          'Published · ops-agent',
          'header Published',
        ],
      ];

      for (const [selector, expected, name] of cases) {
        const badge = container.querySelector(selector);
        expect(badge, `${name} should exist`).not.toBeNull();
        await act(async () => {
          badge!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        });
        expect(open, `${name} tooltip should open on mouseover`).toBe(true);
        expect(tooltip.textContent, `${name} tooltip text`).toBe(expected);

        await act(async () => {
          badge!.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: null }));
        });
        expect(open, `${name} tooltip should hide on mouseout`).toBe(false);

        // Moving pointer back onto badge and then onto a non-tooltip element also hides it.
        await act(async () => {
          badge!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        });
        expect(open, `${name} tooltip should reopen`).toBe(true);
        await act(async () => {
          outside.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
        });
        expect(open, `${name} tooltip should hide when moving outside`).toBe(false);
      }
    } finally {
      Reflect.deleteProperty(HTMLElement.prototype, 'showPopover');
      Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover');
    }
  });

  it('distinguishes unconfirmed pending flags from confirmed flags in badges and tooltips', () => {
    const thread = makeThread('t-pending', { title: 'Pending Private', flags: ['private'] });
    const unconfirmedIntent: Intent = {
      id: 'flag-1',
      threadId: 't-pending',
      action: { action: 'set_flag', id: 't-pending', flag: 'private', enabled: true },
      at: 1,
    };
    const pendingMap = pendingThreadFlags([unconfirmedIntent]);
    expect([...(pendingMap.get('t-pending') ?? [])]).toEqual(['private']);

    const div = document.createElement('div');
    div.innerHTML = renderToStaticMarkup(
      <ThreadLabel thread={thread} pendingFlags={pendingMap.get('t-pending')} />,
    );
    const pendingMark = div.querySelector('svg[data-pending="true"]');
    expect(pendingMark).not.toBeNull();
    expect(pendingMark?.getAttribute('class')).toContain('flag-pending');
    expect(pendingMark?.getAttribute('aria-label')).toBe('Private thread (applying)');
    expect(pendingMark?.getAttribute('data-tooltip')).toBe(
      'Applying private thread · waiting for confirmation',
    );

    div.innerHTML = renderToStaticMarkup(
      <ThreadTooltip
        thread={thread}
        status="Idle"
        pendingFlags={pendingMap.get('t-pending')}
      />,
    );
    const pendingLines = [...div.querySelectorAll('[role="tooltip"] > div')].map(
      (el) => el.textContent,
    );
    expect(pendingLines).toContain('Applying private thread · waiting for confirmation');
    expect(pendingLines).not.toContain('Private · no trace');

    // Once answered (rev assigned), pendingThreadFlags clears and UI renders confirmed state.
    const confirmedMap = pendingThreadFlags([{ ...unconfirmedIntent, rev: 2 }]);
    expect(confirmedMap.size).toBe(0);

    div.innerHTML = renderToStaticMarkup(
      <ThreadLabel thread={thread} pendingFlags={confirmedMap.get('t-pending')} />,
    );
    const confirmedMark = div.querySelector('svg[aria-label="Private thread"]');
    expect(confirmedMark?.getAttribute('data-pending')).toBeNull();
    expect(confirmedMark?.getAttribute('data-tooltip')).toBe('Private · no trace');
  });

  it('holds compose_send behind pending set_flag and aborts send when enabling flag fails', async () => {
    tauriMocks.invoke.mockClear();

    // 1. Send waits until set_flag confirms before invoking compose_send.
    beginFlagChange('t-order', 'intent-confirm');
    const sent = submit(
      {
        id: 'msg-1',
        threadId: 't-order',
        prompt: 'Secret prompt',
        skills: [],
        attachments: [],
        delivery: 'steer',
      },
      null,
    );
    await Promise.resolve();
    await Promise.resolve();
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === 'compose_send'),
    ).toHaveLength(0);

    confirmFlagChange('t-order', 'intent-confirm');
    await sent;
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === 'compose_send'),
    ).toHaveLength(1);

    // 2. If enabling set_flag is refused, submit rejects with FlagChangeFailed and never calls compose_send.
    tauriMocks.invoke.mockClear();
    beginFlagChange('t-fail', 'intent-fail');
    const failedSend = submit(
      {
        id: 'msg-2',
        threadId: 't-fail',
        prompt: 'Must not leak',
        skills: [],
        attachments: [],
        delivery: 'steer',
      },
      null,
    );
    await Promise.resolve();
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === 'compose_send'),
    ).toHaveLength(0);

    failFlagChange('t-fail', 'intent-fail', true, new Error('Gateway not ready'));
    await expect(failedSend).rejects.toBeInstanceOf(FlagChangeFailed);
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === 'compose_send'),
    ).toHaveLength(0);

    // 3. If enabling set_flag fails while a send is still waiting on pre-send work (e.g. uploads),
    // oneSendAtATime captured the flag barrier when Send was pressed and aborts before compose_send.
    tauriMocks.invoke.mockClear();
    let releaseUpload!: () => void;
    const upload = new Promise<void>((resolve) => {
      releaseUpload = resolve;
    });
    beginFlagChange('t-upload', 'intent-upload');
    const gatedSend = oneSendAtATime('t-upload', async () => {
      await upload;
      await submit(
        {
          id: 'msg-3',
          threadId: 't-upload',
          prompt: 'Must not leak after upload',
          skills: [],
          attachments: [],
          delivery: 'steer',
        },
        null,
      );
    });
    failFlagChange('t-upload', 'intent-upload', true, new Error('Gateway down'));
    releaseUpload();
    await expect(gatedSend).rejects.toBeInstanceOf(FlagChangeFailed);
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === 'compose_send'),
    ).toHaveLength(0);
  });
});
