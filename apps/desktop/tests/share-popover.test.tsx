// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { approvalAsk, ApprovalPanel } from '../src/Approval';
import {
  displayAudienceLabel,
  resetArtifactSharesForTest,
  setArtifactShareLiveSync,
  SHARES_CHANGED_EVENT,
  type ArtifactShare,
  type ShareProviderInfo,
} from '../src/artifactShares';
import { BriefBar } from '../src/BriefBar';
import FileEditor from '../src/FileEditor';
import { Actions, DaemonCapabilities, FileHost, FileThread, OpenSettings } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { KeyConfig } from '../src/keys';
import { PlanPane } from '../src/PlanPane';
import { clearDebugErrors, debugErrors } from '../src/report';
import { Settings } from '../src/Settings';
import type { SettingTarget } from '../src/settingsIndex';
import { ActiveSharesSettings, ShareTrigger } from '../src/SharePopover';
import { defaultConfig, type Artifact, type Item, type Thread } from '../src/types';
import type { Updates } from '../src/UpdateControls';

const mocks = vi.hoisted(() => {
  const eventHandlers = new Map<string, Set<(event: { payload: unknown }) => void>>();
  return {
    eventHandlers,
    workflow:
      vi.fn<
        (threadId: string, operation: string, input?: Record<string, unknown>) => Promise<unknown>
      >(),
    backend: vi.fn<(method: string, params?: Record<string, unknown>) => Promise<unknown>>(),
    actApi: vi.fn<(action: unknown) => Promise<unknown>>(),
    invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
    copyText: vi.fn<(text: string) => Promise<void>>(),
    openWebUrl: vi.fn<(url: string) => Promise<void>>(),
  };
});

vi.mock('@tauri-apps/api/core', () => ({ invoke: mocks.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    let set = mocks.eventHandlers.get(name);
    if (!set) {
      set = new Set();
      mocks.eventHandlers.set(name, set);
    }
    set.add(handler);
    return () => {
      set?.delete(handler);
    };
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('../src/api', () => ({
  workflow: mocks.workflow,
  backend: mocks.backend,
  act: mocks.actApi,
  isLinkError: () => false,
}));
vi.mock('../src/clipboard', () => ({
  copyText: mocks.copyText,
}));
vi.mock('../src/openLink', async (original) => ({
  ...(await original<typeof import('../src/openLink')>()),
  openWebUrl: mocks.openWebUrl,
}));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

function emitEvent(name: string, payload: unknown) {
  const set = mocks.eventHandlers.get(name);
  if (!set) return;
  for (const handler of [...set]) {
    handler({ payload });
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const ORG_PROVIDER: ShareProviderInfo = {
  id: 'team-docs',
  label: 'Team Docs',
  audienceKind: 'org',
  audienceLabel: 'Your organization',
  capabilities: {
    browserUrl: true,
    authGated: true,
    liveUpdates: true,
    offlineDurable: true,
    supportsEmailAcl: false,
  },
  status: { kind: 'ready' },
};

const PUBLIC_LINK_PROVIDER: ShareProviderInfo = {
  id: 'public-paste',
  label: 'Public Paste',
  audienceKind: 'anyone_with_link',
  audienceLabel: 'Anyone with the link',
  capabilities: {
    browserUrl: true,
    authGated: false,
    liveUpdates: true,
    offlineDurable: true,
    supportsEmailAcl: false,
  },
  status: { kind: 'ready' },
};

const SNAPSHOT_ONLY_PROVIDER: ShareProviderInfo = {
  id: 'immutable-paste',
  label: 'Immutable Paste',
  audienceKind: 'org',
  audienceLabel: 'Your organization',
  capabilities: {
    browserUrl: true,
    authGated: true,
    liveUpdates: false,
    offlineDurable: true,
    supportsEmailAcl: false,
  },
  status: { kind: 'ready' },
};

function makeShare(overrides: Partial<ArtifactShare> = {}): ArtifactShare {
  return {
    id: 'share-1',
    host: '',
    threadId: 'thread-1',
    provider: 'team-docs',
    providerLabel: 'Team Docs',
    targetKind: 'brief',
    targetRef: 'brief-1',
    title: 'Weekly Status Brief',
    url: 'https://share.example.test/b/abc123',
    audienceKind: 'org',
    audienceLabel: 'Your organization',
    audienceEmails: [],
    liveSync: false,
    revision: 1,
    sha256: 'deadbeef',
    localChanged: false,
    state: 'active',
    updatedAt: '2026-12-10T10:00:00Z',
    ...overrides,
  };
}

function makeThread(overrides: Partial<Thread> = {}): Thread {
  return {
    id: 'thread-1',
    title: 'Release notes',
    cwd: '/workspace/demo',
    model: 'test-model',
    effort: 'medium',
    window: 128_000,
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

const dummyUpdates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  resetArtifactSharesForTest();
  clearDebugErrors();
  setHostsForTest({
    self: { id: 'host-local', name: 'local-box' },
    hosts: [
      {
        id: 'host-remote',
        name: 'remote-box',
        state: 'connected',
        daemon: { host: 'host-remote', capabilities: [] },
      },
    ],
    config: { defaultHost: '', hosts: [] },
  });
  mocks.eventHandlers.clear();
  mocks.workflow.mockReset();
  mocks.backend.mockReset();
  mocks.actApi.mockReset();
  mocks.invoke.mockReset();
  mocks.copyText.mockReset();
  mocks.openWebUrl.mockReset();

  mocks.copyText.mockResolvedValue(undefined);
  mocks.openWebUrl.mockResolvedValue(undefined);
  mocks.backend.mockResolvedValue({ models: [], errors: [], sounds: [] });
  mocks.actApi.mockResolvedValue(undefined);
  mocks.invoke.mockImplementation(async (command) => {
    if (command === 'user_themes') return { folder: '/fixture/themes', files: [] };
    return undefined;
  });

  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  resetArtifactSharesForTest();
  clearDebugErrors();
  container.remove();
  vi.unstubAllGlobals();
});

async function renderWithCaps(
  node: ReactNode,
  capabilities: readonly string[] = [],
  onOpenSettings?: (target?: SettingTarget) => void,
) {
  await act(async () => {
    root.render(
      <DaemonCapabilities value={capabilities}>
        <OpenSettings value={onOpenSettings}>{node}</OpenSettings>
      </DaemonCapabilities>,
    );
  });
}

function buttonByText(rootEl: ParentNode, text: string): HTMLButtonElement | undefined {
  return [...rootEl.querySelectorAll<HTMLButtonElement>('button')].find(
    (btn) => btn.textContent?.trim() === text,
  );
}

describe('SharePopover and ShareTrigger', () => {
  it('creates a snapshot share with immediate optimistic feedback, copies only after clipboard write resolves, and supports manual Update link when localChanged is true', async () => {
    const createGate = deferred<{ share: ArtifactShare }>();
    const updateGate = deferred<{ share: ArtifactShare }>();
    const copyGate = deferred<void>();
    let currentShares: ArtifactShare[] = [];

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: currentShares };
      if (op === 'share_create') return createGate.promise;
      if (op === 'share_update') return updateGate.promise;
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );

    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
    expect(trigger).not.toBeNull();
    expect(container.querySelector('[data-live-share="true"]')).toBeNull();

    await act(async () => {
      trigger.click();
    });

    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog).not.toBeNull();
    expect(dialog.textContent).toContain('Team Docs');
    expect(dialog.textContent).toContain('Your organization');

    // Live sync defaults OFF (Snapshot mode).
    const liveCheckbox = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(liveCheckbox.checked).toBe(false);

    // Click Create link -> immediate optimistic pending feedback BEFORE IPC resolves.
    const createBtn = buttonByText(dialog, 'Create link')!;
    await act(async () => {
      createBtn.click();
    });
    expect(buttonByText(dialog, 'Creating link…')?.disabled).toBe(true);
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_create', {
      provider: 'team-docs',
      targetKind: 'brief',
      targetRef: 'brief-1',
      title: 'Weekly Status Brief',
      liveSync: false,
      audienceKind: 'org',
    });

    // Resolve create with pending clipboard write -> shows "Copying…" until clipboard resolves.
    mocks.copyText.mockReturnValueOnce(copyGate.promise);
    const created = makeShare({ localChanged: false, liveSync: false });
    currentShares = [created];
    await act(async () => {
      createGate.resolve({ share: created });
      await createGate.promise;
    });

    expect(mocks.copyText).toHaveBeenCalledWith(created.url);
    expect(dialog.querySelector<HTMLInputElement>('input.share-url-input')?.value).toBe(
      created.url,
    );
    expect(buttonByText(dialog, 'Copying…')?.disabled).toBe(true);
    expect(buttonByText(dialog, 'Copied')).toBeUndefined();

    await act(async () => {
      copyGate.resolve();
      await copyGate.promise;
    });
    expect(buttonByText(dialog, 'Copied')).toBeDefined();

    // Simulate local edits detected by daemon (`localChanged: true`, snapshot mode).
    currentShares = [{ ...created, localChanged: true }];
    await act(async () => {
      emitEvent(SHARES_CHANGED_EVENT, { host: '', threadId: 'thread-1', shareId: created.id });
    });

    const updateBtn = buttonByText(dialog, 'Update link')!;
    expect(updateBtn).toBeDefined();
    expect(dialog.textContent).toContain('Local changes');

    await act(async () => {
      updateBtn.click();
    });
    expect(buttonByText(dialog, 'Updating…')?.disabled).toBe(true);
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_update', { id: created.id });

    const updated = { ...created, revision: 2, localChanged: false };
    currentShares = [updated];
    await act(async () => {
      updateGate.resolve({ share: updated });
      await updateGate.promise;
    });

    expect(buttonByText(dialog, 'Update link')).toBeUndefined();
  });

  it('toggles Live sync optimistically, disables checkbox while in flight, and shows/hides the visible Live pill on both artifact header and Active Shares list', async () => {
    let currentShare = makeShare({ liveSync: false });
    const enableGate = deferred<{ share: ArtifactShare }>();
    const disableGate = deferred<{ share: ArtifactShare }>();
    let toggleCalls = 0;

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [currentShare] };
      if (op === 'share_set_live_sync') {
        toggleCalls += 1;
        return toggleCalls === 1 ? enableGate.promise : disableGate.promise;
      }
      return {};
    });

    await renderWithCaps(
      <div>
        <div data-testid="header">
          <ShareTrigger
            threadId="thread-1"
            targetKind="brief"
            targetRef="brief-1"
            title="Weekly Status Brief"
          />
        </div>
        <div data-testid="settings-shares">
          <ActiveSharesSettings fail={vi.fn()} />
        </div>
      </div>,
    );

    const header = container.querySelector('[data-testid="header"]')!;
    const settingsShares = container.querySelector('[data-testid="settings-shares"]')!;

    // Initially snapshot -> no Live pill on header or Active Shares.
    expect(header.querySelector('[data-live-share="true"]')).toBeNull();
    expect(settingsShares.querySelector('[data-live-share="true"]')).toBeNull();

    // Open popover and enable Live sync.
    await act(async () => {
      header.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    const liveToggle = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(liveToggle.checked).toBe(false);

    // Toggle ON -> immediate optimistic Live pill in header AND Active Shares, checkbox disabled while in flight.
    await act(async () => {
      liveToggle.click();
    });
    expect(liveToggle.checked).toBe(true);
    expect(liveToggle.disabled).toBe(true);
    expect(header.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    expect(settingsShares.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_set_live_sync', {
      id: currentShare.id,
      liveSync: true,
    });

    currentShare = { ...currentShare, liveSync: true };
    await act(async () => {
      enableGate.resolve({ share: currentShare });
      await enableGate.promise;
    });
    expect(liveToggle.disabled).toBe(false);
    expect(header.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    expect(settingsShares.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');

    // Toggle OFF -> immediately hides Live pill on both BEFORE IPC settles!
    await act(async () => {
      liveToggle.click();
    });
    expect(liveToggle.checked).toBe(false);
    expect(liveToggle.disabled).toBe(true);
    expect(header.querySelector('[data-live-share="true"]')).toBeNull();
    expect(settingsShares.querySelector('[data-live-share="true"]')).toBeNull();

    currentShare = { ...currentShare, liveSync: false };
    await act(async () => {
      disableGate.resolve({ share: currentShare });
      await disableGate.promise;
    });
    expect(liveToggle.disabled).toBe(false);
    expect(header.querySelector('[data-live-share="true"]')).toBeNull();
    expect(settingsShares.querySelector('[data-live-share="true"]')).toBeNull();
  });

  it('serializes per-share Live-sync mutations, rolls back strictly to confirmed server state, and refreshes once settled', async () => {
    const confirmedInitial = makeShare({ id: 'share-race', liveSync: false });
    const firstGate = deferred<{ share: ArtifactShare }>();
    const secondGate = deferred<{ share: ArtifactShare }>();
    const started: boolean[] = [];
    let listCalls = 0;

    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        listCalls += 1;
        return { shares: [confirmedInitial] };
      }
      if (op === 'share_set_live_sync') {
        const want = Boolean(input?.liveSync);
        started.push(want);
        return started.length === 1 ? firstGate.promise : secondGate.promise;
      }
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );
    const listBefore = listCalls;

    // Queue two mutations back-to-back: second must wait for first on the wire.
    let firstPromise!: Promise<ArtifactShare>;
    let secondPromise!: Promise<ArtifactShare>;
    await act(async () => {
      firstPromise = setArtifactShareLiveSync(confirmedInitial, true, 'thread-1');
      secondPromise = setArtifactShareLiveSync(confirmedInitial, false, 'thread-1');
    });
    expect(started).toEqual([true]);

    // First fails -> must NOT overwrite second's in-flight optimistic state, then starts second.
    await act(async () => {
      firstGate.reject(new Error('transient error'));
      await firstPromise.catch(() => {});
    });
    expect(started).toEqual([true, false]);

    // Second also fails -> must roll back strictly to confirmed server state (`liveSync: false`), NOT `true`!
    await act(async () => {
      secondGate.reject(new Error('second error'));
      await secondPromise.catch(() => {});
    });
    expect(container.querySelector('[data-live-share="true"]')).toBeNull();
    // Triggers a clean refresh once the final in-flight mutation settles.
    expect(listCalls).toBeGreaterThan(listBefore);
  });

  it('rolls back optimistic Live sync toggle and shows inline popover error if daemon rejects', async () => {
    const share = makeShare({ liveSync: false });
    const rejectGate = deferred<{ share: ArtifactShare }>();

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [share] };
      if (op === 'share_set_live_sync') return rejectGate.promise;
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    const liveToggle = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')!;

    await act(async () => {
      liveToggle.click();
    });
    expect(container.querySelector('[data-live-share="true"]')).not.toBeNull();

    await act(async () => {
      rejectGate.reject(new Error('Provider offline'));
      await rejectGate.promise.catch(() => {});
    });

    expect(container.querySelector('[data-live-share="true"]')).toBeNull();
    expect(liveToggle.checked).toBe(false);
    expect(dialog.querySelector('[role="alert"]')?.textContent).toContain('Provider offline');
  });

  it('hides Live sync toggle when provider does not support live updates or providers have not loaded', async () => {
    const share = makeShare({ provider: 'immutable-paste', providerLabel: 'Immutable Paste' });
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [SNAPSHOT_ONLY_PROVIDER] };
      if (op === 'share_list') return { shares: [share] };
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();
  });

  it('disables Share button on private threads with exact tooltip and issues no sharing RPCs', async () => {
    const privateThread = makeThread({ flags: ['private'] });
    await renderWithCaps(
      <BriefBar
        brief={{
          id: 'brief-private',
          threadId: privateThread.id,
          title: 'Private notes',
          at: '2026-12-10T10:00:00Z',
          revision: 1,
          unread: false,
          archived: false,
        }}
        owner={privateThread}
      />,
    );

    const shareBtn = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
    expect(shareBtn).not.toBeNull();
    expect(shareBtn.disabled).toBe(true);
    expect(shareBtn.title).toBe('Private threads cannot be shared');
    expect(mocks.workflow).not.toHaveBeenCalled();

    await act(async () => {
      shareBtn.click();
    });
    expect(document.body.querySelector('.share-popover')).toBeNull();
  });

  it('fails closed in BriefBar when brief has threadId but owner is not yet loaded, issuing zero share_list calls', async () => {
    await renderWithCaps(
      <BriefBar
        brief={{
          id: 'brief-cold',
          threadId: 'thread-unloaded',
          title: 'Unloaded owner brief',
          at: '2026-12-10T10:00:00Z',
          revision: 1,
          unread: false,
          archived: false,
        }}
      />,
    );

    const shareBtn = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
    expect(shareBtn).not.toBeNull();
    expect(shareBtn.disabled).toBe(true);
    expect(shareBtn.dataset.shareDisabled).toBe('unavailable');
    expect(mocks.workflow).not.toHaveBeenCalled();
  });

  it('logs background read failures via reportUnscoped without waking any thread agent', async () => {
    mocks.workflow.mockRejectedValue(new Error('daemon busy'));

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-idle"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );

    expect(mocks.actApi).not.toHaveBeenCalled();
    expect(debugErrors().some((entry) => entry.includes('daemon busy'))).toBe(true);
  });

  it('shows inline sign-in button for sign_in_required and setup hint + Settings button for unconfigured providers', async () => {
    const signInProvider: ShareProviderInfo = {
      ...ORG_PROVIDER,
      status: { kind: 'sign_in_required', account: 'team-cloud', label: 'Team Cloud' },
    };
    const unconfiguredProvider: ShareProviderInfo = {
      id: 'git-gist',
      label: 'Code Gists',
      audienceKind: 'anyone_with_link',
      audienceLabel: 'Anyone with the link',
      capabilities: {
        browserUrl: true,
        authGated: false,
        liveUpdates: false,
        offlineDurable: true,
        supportsEmailAcl: false,
      },
      status: { kind: 'unconfigured', hint: 'Add a personal access token in Settings.' },
    };
    let currentProviders: ShareProviderInfo[] = [signInProvider, unconfiguredProvider];

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: currentProviders };
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    const openSettings = vi.fn();
    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="plan"
        targetRef="plan-1"
        title="Migration plan"
      />,
      [],
      openSettings,
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });

    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    const signInBtn = buttonByText(dialog, 'Sign in with Team Cloud')!;
    expect(signInBtn).toBeDefined();

    // Clicking Sign in ensures the missing sign-in config before calling `sign_in_begin`.
    await act(async () => {
      signInBtn.click();
    });
    expect(mocks.backend).toHaveBeenCalledWith('ensure_sign_in', { account: 'team-cloud' });
    expect(mocks.invoke).toHaveBeenCalledWith('sign_in_begin', { account: 'team-cloud' });
    expect(dialog.textContent).toContain('Finish signing in to Team Cloud in your browser');

    // Switch provider selector to unconfigured provider -> displays hint and Settings → Active Shares button.
    const select = dialog.querySelector<HTMLSelectElement>('select[aria-label="Share provider"]')!;
    expect(select).not.toBeNull();
    await act(async () => {
      select.value = 'git-gist';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(dialog.textContent).toContain('Add a personal access token in Settings.');
    const settingsBtn = buttonByText(dialog, 'Settings → Active Shares')!;
    expect(settingsBtn).toBeDefined();
    await act(async () => {
      settingsBtn.click();
    });
    expect(openSettings).toHaveBeenCalledWith({ page: 'sharing', group: 'Active Shares' });

    // Reopen after OAuth finishes and emits river-pilot-sign-in -> flips to ready.
    currentProviders = [ORG_PROVIDER];
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    await act(async () => {
      emitEvent('river-pilot-sign-in', { account: 'team-cloud' });
    });
    const reopened = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(buttonByText(reopened, 'Create link')).toBeDefined();
  });

  it('shows all unconfigured provider hints cleanly when no provider is configured', async () => {
    const providers: ShareProviderInfo[] = [
      {
        ...ORG_PROVIDER,
        status: { kind: 'unconfigured', hint: 'Connect your workspace account to enable links.' },
      },
      {
        ...PUBLIC_LINK_PROVIDER,
        status: { kind: 'unconfigured', hint: 'Configure an endpoint URL in config.toml.' },
      },
    ];
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers };
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="file"
        targetRef="README.md"
        title="README.md"
      />,
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain('Connect your workspace account to enable links.');
    expect(dialog.textContent).toContain('Configure an endpoint URL in config.toml.');
    expect(buttonByText(dialog, 'Settings → Active Shares')).toBeDefined();
  });

  it('renders anyone_with_link audience clearly as "Anyone with the link" with warning styling and never "Private"', async () => {
    const mislabeledPublicProvider: ShareProviderInfo = {
      ...PUBLIC_LINK_PROVIDER,
      audienceLabel: 'Private link',
    };
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [mislabeledPublicProvider] };
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    await renderWithCaps(
      <ShareTrigger threadId="thread-1" targetKind="file" targetRef="notes.md" title="notes.md" />,
    );

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });

    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    const badge = dialog.querySelector<HTMLElement>('[data-audience="anyone_with_link"]')!;
    expect(badge).not.toBeNull();
    expect(badge.classList.contains('share-audience-warning')).toBe(true);
    expect(badge.textContent).toBe('Anyone with the link');
    expect(dialog.textContent).not.toMatch(/\bPrivate\b/);
  });

  it('shows honest revoke copy note, updates optimistically on Revoke, and transitions cleanly when revoked', async () => {
    const share = makeShare({ liveSync: true });
    const revokeGate = deferred<{ share: ArtifactShare }>();
    let currentShares: ArtifactShare[] = [share];

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: currentShares };
      if (op === 'share_revoke') return revokeGate.promise;
      return {};
    });

    await renderWithCaps(
      <div>
        <div data-testid="header">
          <ShareTrigger
            threadId="thread-1"
            targetKind="brief"
            targetRef="brief-1"
            title="Weekly Status Brief"
          />
        </div>
        <div data-testid="settings-shares">
          <ActiveSharesSettings fail={vi.fn()} />
        </div>
      </div>,
    );

    const header = container.querySelector('[data-testid="header"]')!;
    const settingsShares = container.querySelector('[data-testid="settings-shares"]')!;
    expect(header.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    expect(settingsShares.querySelectorAll('.active-share-row')).toHaveLength(1);

    await act(async () => {
      header.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain(
      "Stops future access immediately; already-downloaded copies aren't affected.",
    );

    // Click Revoke -> immediately hides Live pill, shows pending revoke warning, and disables Revoke as "Revoking…".
    const revokeBtn = buttonByText(dialog, 'Revoke')!;
    await act(async () => {
      revokeBtn.click();
    });
    expect(header.querySelector('[data-live-share="true"]')).toBeNull();
    expect(buttonByText(dialog, 'Revoking…')?.disabled).toBe(true);
    expect(dialog.textContent).toContain('link may stay reachable until this finishes');
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_revoke', { id: share.id });

    // Confirm revoke -> popover transitions cleanly back to unshared with notice, Settings removes row.
    currentShares = [];
    await act(async () => {
      revokeGate.resolve({ share: { ...share, state: 'revoked', liveSync: false } });
      await revokeGate.promise;
    });
    expect(dialog.textContent).toContain('Link revoked.');
    expect(buttonByText(dialog, 'Create link')).toBeDefined();
    expect(settingsShares.querySelectorAll('.active-share-row')).toHaveLength(0);
    expect(settingsShares.textContent).toContain('No active shared links');
  });

  it('displays server-reported pending_revoke shares honestly in both popover and Active Shares', async () => {
    const pendingShare = makeShare({
      id: 'share-pending',
      state: 'pending_revoke',
      liveSync: true,
    });
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [pendingShare] };
      return {};
    });

    await renderWithCaps(
      <div>
        <div data-testid="header">
          <ShareTrigger
            threadId="thread-1"
            targetKind="brief"
            targetRef="brief-1"
            title="Weekly Status Brief"
          />
        </div>
        <div data-testid="settings-shares">
          <ActiveSharesSettings fail={vi.fn()} />
        </div>
      </div>,
    );

    const header = container.querySelector('[data-testid="header"]')!;
    const settingsShares = container.querySelector('[data-testid="settings-shares"]')!;

    // No Live pill while revocation is pending.
    expect(header.querySelector('[data-live-share="true"]')).toBeNull();
    expect(settingsShares.querySelector('[data-live-share="true"]')).toBeNull();
    expect(settingsShares.textContent).toContain(
      'Revoking… the link may stay reachable until this finishes.',
    );
    expect(buttonByText(settingsShares, 'Copy link')?.disabled).toBe(true);
    expect(buttonByText(settingsShares, 'Revoking…')?.disabled).toBe(true);

    // Popover shows honest pending_revoke UI, hides Create link, disables Live sync.
    await act(async () => {
      header.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain(
      'Revoking… the link may stay reachable until this finishes.',
    );
    expect(buttonByText(dialog, 'Create link')).toBeUndefined();
    expect(dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')?.disabled).toBe(true);
    expect(buttonByText(dialog, 'Revoking…')?.disabled).toBe(true);
  });

  it('moves focus into SharePopover on open, restores focus to trigger on Escape/outside-click, and toggles cleanly via Live pill', async () => {
    const share = makeShare({ liveSync: true });
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [share] };
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        threadId="thread-1"
        targetKind="brief"
        targetRef="brief-1"
        title="Weekly Status Brief"
      />,
    );

    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
    const livePill = container.querySelector<HTMLButtonElement>('button[data-live-share="true"]')!;

    // Open -> focus moves inside popover dialog.
    await act(async () => {
      trigger.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.contains(document.activeElement)).toBe(true);

    // Clicking Live pill while open closes popover cleanly (does not reopen) and restores focus.
    await act(async () => {
      livePill.click();
    });
    expect(document.body.querySelector('.share-popover')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Reopen and close via Escape -> restores focus to trigger.
    await act(async () => {
      trigger.click();
    });
    expect(document.body.querySelector('.share-popover')).not.toBeNull();
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(document.body.querySelector('.share-popover')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Reopen and close via outside click -> restores focus to trigger.
    await act(async () => {
      trigger.click();
    });
    expect(document.body.querySelector('.share-popover')).not.toBeNull();
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    });
    expect(document.body.querySelector('.share-popover')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it('shows remote-host agent guidance message with zero dead controls and zero peer RPCs on remote hosts', async () => {
    mocks.workflow.mockImplementation(async () => {
      throw new Error('should not issue any peer share workflow RPCs');
    });

    await renderWithCaps(
      <ShareTrigger
        host="host-remote"
        threadId="thread-remote"
        targetKind="brief"
        targetRef="brief-remote"
        title="Remote Brief"
      />,
    );

    expect(mocks.workflow).not.toHaveBeenCalled();

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });

    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog).not.toBeNull();
    expect(dialog.textContent).toContain('Ask the agent on remote-box to share this');
    expect(buttonByText(dialog, 'Create link')).toBeUndefined();
    expect(buttonByText(dialog, 'Revoke')).toBeUndefined();
    expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();
    expect(mocks.workflow).not.toHaveBeenCalled();
  });

  it('never leaks workspace A file share controls into workspace B when relative targetRef lookup is delayed or fails', async () => {
    const wsAShare = makeShare({
      id: 'share-ws-a',
      threadId: 'thread-ws-a',
      targetKind: 'file',
      targetRef: 'report.md',
      title: 'Workspace A Report',
      url: 'https://share.example.test/f/workspace-a-secret',
      liveSync: true,
    });
    const wsBDelayed = deferred<{ shares: ArtifactShare[] }>();

    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (input?.cwd === '/workspace/a') return { shares: [wsAShare] };
        if (input?.cwd === '/workspace/b') return wsBDelayed.promise;
        return { shares: [wsAShare] };
      }
      return {};
    });

    await renderWithCaps(
      <div>
        <div data-testid="ws-a">
          <ShareTrigger
            threadId="thread-ws-a"
            targetKind="file"
            targetRef="report.md"
            cwd="/workspace/a"
            title="report.md"
          />
        </div>
        <div data-testid="ws-b">
          <ShareTrigger
            threadId="thread-ws-b"
            targetKind="file"
            targetRef="report.md"
            cwd="/workspace/b"
            title="report.md"
          />
        </div>
      </div>,
    );

    const wsAEl = container.querySelector('[data-testid="ws-a"]')!;
    const wsBEl = container.querySelector('[data-testid="ws-b"]')!;

    // Workspace A shows its active Live badge; Workspace B (delayed lookup) MUST NOT inherit it!
    expect(wsAEl.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    expect(wsBEl.querySelector('[data-live-share="true"]')).toBeNull();

    await act(async () => {
      wsBEl.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const delayedDialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(delayedDialog.textContent).not.toContain(wsAShare.url);
    expect(buttonByText(delayedDialog, 'Copy link')).toBeUndefined();
    expect(buttonByText(delayedDialog, 'Revoke')).toBeUndefined();

    // Now fail Workspace B's lookup -> Workspace B MUST STILL never show Workspace A's share!
    await act(async () => {
      wsBDelayed.reject(new Error('daemon busy'));
      await Promise.resolve();
    });
    expect(wsBEl.querySelector('[data-live-share="true"]')).toBeNull();
    const afterFailDialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(afterFailDialog.textContent).not.toContain(wsAShare.url);
    expect(buttonByText(afterFailDialog, 'Copy link')).toBeUndefined();
    expect(buttonByText(afterFailDialog, 'Revoke')).toBeUndefined();
  });

  it('shows "Live sync paused: <reason>" and a one-click "Retry sync" button in both SharePopover and ActiveSharesSettings', async () => {
    let currentShare = makeShare({
      id: 'share-paused-1',
      liveSync: true,
      liveSyncError: 'Provider returned 503',
    });

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [currentShare] };
      if (op === 'share_update') {
        const next: ArtifactShare = { ...currentShare, revision: currentShare.revision + 1 };
        delete next.liveSyncError;
        currentShare = next;
        return { share: currentShare };
      }
      return {};
    });

    await renderWithCaps(
      <div>
        <ShareTrigger threadId="thread-1" targetKind="brief" targetRef="brief-1" title="Brief A" />
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
    );

    // 1. ActiveSharesSettings renders paused notice + Retry sync button.
    const settingsRow = container.querySelector<HTMLElement>('[data-share-id="share-paused-1"]')!;
    expect(settingsRow.textContent).toContain('Live sync paused: Provider returned 503');
    const settingsRetry = buttonByText(settingsRow, 'Retry sync')!;
    expect(settingsRetry).toBeDefined();

    // 2. Open SharePopover -> also renders paused notice + Retry sync button.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain('Live sync paused: Provider returned 503');
    const popoverRetry = buttonByText(dialog, 'Retry sync')!;
    expect(popoverRetry).toBeDefined();

    // Clicking "Retry sync" in SharePopover invokes `share_update` and clears the paused notice!
    await act(async () => {
      popoverRetry.click();
    });
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_update', {
      id: 'share-paused-1',
    });
    expect(dialog.textContent).not.toContain('Live sync paused:');

    // Re-pause and click "Retry sync" from ActiveSharesSettings -> also invokes `share_update`!
    currentShare = { ...currentShare, liveSyncError: 'Sign in required' };
    await act(async () => {
      emitEvent(SHARES_CHANGED_EVENT, { host: 'host-local' });
    });
    const updatedRow = container.querySelector<HTMLElement>('[data-share-id="share-paused-1"]')!;
    expect(updatedRow.textContent).toContain('Live sync paused: Sign in required');
    await act(async () => {
      buttonByText(updatedRow, 'Retry sync')!.click();
    });
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_update', {
      id: 'share-paused-1',
    });
    expect(updatedRow.textContent).not.toContain('Live sync paused:');
  });

  it('refreshes share status on every SharePopover open so snapshot edits immediately surface Update link without an event', async () => {
    let localChanged = false;
    let listCalls = 0;
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        listCalls += 1;
        return { shares: [makeShare({ localChanged, liveSync: false })] };
      }
      return {};
    });

    await renderWithCaps(
      <ShareTrigger threadId="thread-1" targetKind="brief" targetRef="brief-1" title="Brief A" />,
    );

    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;

    // First open: localChanged is false -> no Update link button yet.
    await act(async () => {
      trigger.click();
    });
    expect(
      buttonByText(document.body.querySelector('.share-popover')!, 'Update link'),
    ).toBeUndefined();

    // Close popover.
    await act(async () => {
      trigger.click();
    });
    expect(document.body.querySelector('.share-popover')).toBeNull();

    // Local snapshot edit occurs on disk/daemon WITHOUT emitting river-pilot-shares-changed.
    localChanged = true;
    const callsBeforeReopen = listCalls;

    // Reopen popover -> triggers fresh share_list refresh and immediately surfaces Update link!
    await act(async () => {
      trigger.click();
    });
    expect(listCalls).toBeGreaterThan(callsBeforeReopen);
    expect(
      buttonByText(document.body.querySelector('.share-popover')!, 'Update link'),
    ).toBeDefined();
  });

  it('handles pending_publish and abandoned share states cleanly and falls back raw audience kind tokens in displayAudienceLabel', async () => {
    expect(displayAudienceLabel('org', 'org')).toBe('Organization');
    expect(displayAudienceLabel('emails', 'emails')).toBe('Specific people');
    expect(displayAudienceLabel('repo_access', 'repo_access')).toBe('Repository collaborators');
    expect(displayAudienceLabel('anyone_with_link', 'anyone_with_link')).toBe(
      'Anyone with the link',
    );
    expect(displayAudienceLabel('custom', 'custom')).toBe('Restricted');
    expect(displayAudienceLabel('org', 'Your organization')).toBe('Your organization');

    const pendingPublishShare = makeShare({
      id: 'share-pub',
      url: '',
      state: 'pending_publish',
      liveSync: false,
    });
    const abandonedShare = makeShare({
      id: 'share-abandoned',
      title: 'Old Abandoned Share',
      state: 'abandoned',
      liveSync: false,
    });
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [pendingPublishShare, abandonedShare] };
      return {};
    });

    await renderWithCaps(
      <div>
        <ShareTrigger threadId="thread-1" targetKind="brief" targetRef="brief-1" title="Brief A" />
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
    );

    // Abandoned share must never appear in Active Shares; pending_publish renders with disabled actions.
    expect(container.textContent).not.toContain('Old Abandoned Share');
    const settingsRow = container.querySelector<HTMLElement>('[data-share-id="share-pub"]')!;
    expect(settingsRow).not.toBeNull();
    expect(settingsRow.textContent).toContain('Publishing link…');
    expect(buttonByText(settingsRow, 'Copy link')?.disabled).toBe(true);
    expect(buttonByText(settingsRow, 'Revoke')?.disabled).toBe(true);

    // Opening SharePopover on pending_publish shows Publishing link state cleanly.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain('Publishing link');
    expect(buttonByText(dialog, 'Copy link')?.disabled).toBe(true);
    expect(buttonByText(dialog, 'Revoke')?.disabled).toBe(true);
  });

  it('shows cold loading spinner without blocking popover open, and keeps providers cached across switches', async () => {
    const providerGate = deferred<{ providers: ShareProviderInfo[] }>();
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return providerGate.promise;
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    await renderWithCaps(
      <ShareTrigger threadId="thread-1" targetKind="brief" targetRef="brief-1" title="Brief A" />,
    );

    // Popover opens immediately with spinner while providers are cold.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.querySelector('.share-spinner')).not.toBeNull();
    expect(dialog.textContent).toContain('Checking sharing');

    await act(async () => {
      providerGate.resolve({ providers: [ORG_PROVIDER] });
      await providerGate.promise;
    });
    expect(buttonByText(dialog, 'Create link')).toBeDefined();

    // Switch to another brief with slow background refresh -> warm cache shows Create link immediately, no spinner!
    const slowRefresh = deferred<{ providers: ShareProviderInfo[] }>();
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return slowRefresh.promise;
      if (op === 'share_list') return { shares: [] };
      return {};
    });
    await renderWithCaps(
      <ShareTrigger threadId="thread-1" targetKind="brief" targetRef="brief-2" title="Brief B" />,
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const secondDialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(secondDialog.querySelector('.share-spinner')).toBeNull();
    expect(buttonByText(secondDialog, 'Create link')).toBeDefined();
  });
});

describe('Action-bar and Settings integration', () => {
  it('integrates ShareTrigger in PlanPane documentActions and FileEditor fileActions with cwd and cross-thread file matching', async () => {
    const planShare = makeShare({
      id: 'share-plan',
      targetKind: 'plan',
      targetRef: 'plan-42',
      title: 'Rollout plan',
      liveSync: true,
    });
    const fileShare = makeShare({
      id: 'share-file',
      threadId: 'thread-other-agent',
      targetKind: 'file',
      targetRef: 'docs/spec.md',
      title: 'spec.md',
      liveSync: true,
    });
    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (input?.targetKind === 'plan') return { shares: [planShare] };
        if (input?.targetKind === 'file') return { shares: [fileShare] };
      }
      return { shares: [] };
    });
    mocks.invoke.mockImplementation(async (command) => {
      if (command === 'watch_document') {
        return { path: '/workspace/demo/docs/spec.md', content: '# Spec', hash: 'h1' };
      }
      return undefined;
    });

    const planActions = document.createElement('div');
    const fileActions = document.createElement('div');
    document.body.append(planActions, fileActions);

    const plan: Artifact = {
      id: 'plan-42',
      threadId: 'thread-1',
      kind: 'plan',
      title: 'Rollout plan',
      summary: 'Summary',
      text: '# Plan',
      revision: 1,
      at: '2026-12-10T10:00:00Z',
    };

    try {
      await renderWithCaps(
        <>
          <PlanPane
            thread={makeThread()}
            plan={plan}
            view={vi.fn()}
            openPalette={vi.fn()}
            saved={vi.fn()}
            trashed={vi.fn()}
            commands={{ current: null }}
            viewActions={null}
            documentActions={planActions}
            changed={vi.fn()}
          />
          <FileEditor
            path="docs/spec.md"
            cwd="/workspace/demo"
            host={null}
            active={false}
            dirtyChanged={vi.fn()}
            commands={{ current: null }}
            renamed={vi.fn()}
            viewActions={null}
            fileActions={fileActions}
            threadId="thread-1"
            openDocument={vi.fn()}
          />
        </>,
      );

      expect(planActions.querySelector('button[aria-label="Share"]')).not.toBeNull();
      expect(planActions.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');

      expect(fileActions.querySelector('button[aria-label="Share"]')).not.toBeNull();
      expect(fileActions.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
      // File share_list includes `cwd` and omits `threadId` filter so cross-thread/agent shares match.
      expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_list', {
        targetKind: 'file',
        targetRef: 'docs/spec.md',
        cwd: '/workspace/demo',
      });
    } finally {
      planActions.remove();
      fileActions.remove();
    }
  });

  it('prevents cross-host FileEditor tabs from sending share RPCs to the wrong host', async () => {
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_list') return { shares: [] };
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      return {};
    });
    mocks.invoke.mockImplementation(async (command) => {
      if (command === 'watch_document') {
        return { path: '/workspace/demo/local.md', content: '# Local', hash: 'h1' };
      }
      return undefined;
    });

    const localInRemoteActions = document.createElement('div');
    const remoteInLocalActions = document.createElement('div');
    document.body.append(localInRemoteActions, remoteInLocalActions);

    try {
      await renderWithCaps(
        <>
          {/* Local file viewed while active thread is on a remote host -> routes to local daemon (''), NOT thread-remote */}
          <FileHost value="host-remote">
            <FileThread value="thread-remote">
              <FileEditor
                path="local.md"
                cwd="/workspace/demo"
                host={null}
                active={false}
                dirtyChanged={vi.fn()}
                commands={{ current: null }}
                renamed={vi.fn()}
                viewActions={null}
                fileActions={localInRemoteActions}
                openDocument={vi.fn()}
              />
            </FileThread>
          </FileHost>
          {/* Remote file viewed while active thread is local -> hides Share so it never targets local filesystem */}
          <FileHost value={null}>
            <FileThread value="thread-local">
              <FileEditor
                path="remote.md"
                cwd="/remote/demo"
                host="host-remote"
                active={false}
                dirtyChanged={vi.fn()}
                commands={{ current: null }}
                renamed={vi.fn()}
                viewActions={null}
                fileActions={remoteInLocalActions}
                openDocument={vi.fn()}
              />
            </FileThread>
          </FileHost>
        </>,
      );

      expect(localInRemoteActions.querySelector('button[aria-label="Share"]')).not.toBeNull();
      expect(mocks.workflow).toHaveBeenCalledWith('', 'share_list', {
        targetKind: 'file',
        targetRef: 'local.md',
        cwd: '/workspace/demo',
      });
      expect(mocks.workflow).not.toHaveBeenCalledWith(
        'thread-remote',
        'share_list',
        expect.anything(),
      );
      expect(remoteInLocalActions.querySelector('button[aria-label="Share"]')).toBeNull();
    } finally {
      localInRemoteActions.remove();
      remoteInLocalActions.remove();
    }
  });

  it('lists Active Shares under Settings → Sharing, supports search, copy, and one-click revoke', async () => {
    let currentShares: ArtifactShare[] = [
      makeShare({
        id: 'share-settings-1',
        title: 'Architecture Brief',
        liveSync: true,
        audienceKind: 'anyone_with_link',
        audienceLabel: 'Anyone with the link',
        url: 'https://share.example.test/b/arch',
      }),
    ];
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [PUBLIC_LINK_PROVIDER] };
      if (op === 'share_list') return { shares: currentShares };
      if (op === 'share_revoke') {
        const revoked = { ...currentShares[0], state: 'revoked' as const, liveSync: false };
        currentShares = [];
        return { share: revoked };
      }
      return {};
    });

    Element.prototype.scrollIntoView = vi.fn();

    await renderWithCaps(
      <Settings
        config={defaultConfig}
        configPath="/fixture/config.toml"
        updates={dummyUpdates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page: 'sharing', group: 'Active Shares' }}
        close={vi.fn()}
        fail={vi.fn()}
      />,
    );

    const group = container.querySelector<HTMLElement>(
      '.settings-group[data-group="Active Shares"]',
    )!;
    expect(group).not.toBeNull();
    expect(group.textContent).toContain('Architecture Brief');
    expect(group.textContent).toContain('Team Docs');
    expect(group.querySelector('[data-live-share="true"]')?.textContent).toBe('Live');
    const badge = group.querySelector<HTMLElement>('[data-audience="anyone_with_link"]')!;
    expect(badge.textContent).toBe('Anyone with the link');
    expect(badge.classList.contains('share-audience-warning')).toBe(true);

    // Search Settings for "sharing" surfaces Active Shares.
    const searchInput = container.querySelector<HTMLInputElement>(
      '[aria-label="Search settings"]',
    )!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        searchInput,
        'sharing',
      );
      searchInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(group.hasAttribute('data-search-hidden')).toBe(false);

    // Copy link and one-click Revoke from Settings.
    await act(async () => {
      buttonByText(group, 'Copy link')!.click();
    });
    expect(mocks.copyText).toHaveBeenCalledWith('https://share.example.test/b/arch');
    expect(buttonByText(group, 'Copied')).toBeDefined();

    await act(async () => {
      buttonByText(group, 'Revoke')!.click();
    });
    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_revoke', {
      id: 'share-settings-1',
    });
    expect(group.querySelectorAll('.active-share-row')).toHaveLength(0);
  });
});

describe('Approval card for share_artifact', () => {
  const approvalItem = (args: Record<string, unknown>, reason?: string): Item => ({
    id: 'approval-share-1',
    threadId: 'thread-1',
    kind: 'approval',
    state: 'pending',
    text: `share_artifact\n${JSON.stringify(args, null, 2)}`,
    request: { id: 'req-share-1', question: false, reason },
  });

  it('renders structured share_artifact publish approval card with reason "share", target, provider, audience, live-sync mode, and file size', async () => {
    const snapshotItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'file',
        targetRef: 'reports/q4-summary.md',
        title: 'Q4 Summary',
        provider: 'team-docs',
        providerLabel: 'Team Docs',
        audienceKind: 'org',
        audienceLabel: 'Your organization',
        liveSync: false,
        sizeBytes: 15_360,
      },
      'share',
    );

    expect(approvalAsk(snapshotItem)).toEqual({
      kind: 'share',
      target: 'reports/q4-summary.md',
      targetKind: 'file',
      title: 'Q4 Summary',
      providerId: 'team-docs',
      providerLabel: 'Team Docs',
      provider: 'Team Docs',
      audience: 'Your organization',
      audienceKind: 'org',
      audienceLabel: 'Your organization',
      audienceEmails: [],
      liveSync: false,
      sizeLabel: '15 KB',
    });

    const dispatch = vi.fn(async () => ({}));
    await renderWithCaps(
      <Actions value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread-1" items={[snapshotItem]} fail={vi.fn()} />
      </Actions>,
    );

    const card = container.querySelector<HTMLElement>('.approval-card')!;
    expect(card.querySelector('.approval-heading')?.textContent).toContain(
      'Approval needed · share artifact',
    );
    expect(card.textContent).toContain('Q4 Summary');
    expect(card.textContent).toContain('reports/q4-summary.md');
    expect(card.textContent).toContain('Team Docs');
    expect(card.textContent).toContain('Your organization');
    expect(card.textContent).toContain('Snapshot');
    expect(card.textContent).toContain('15 KB');
    expect(card.querySelector('.approval-reason')?.textContent).toContain(
      'publishes it outside River Pilot',
    );
  });

  it('resolves omitted provider and audience from cached useShareProviders and renders anyone_with_link warning badge', async () => {
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [PUBLIC_LINK_PROVIDER] };
      return {};
    });

    const minimalPublishItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'brief',
        targetRef: 'brief-99',
        liveSync: true,
        sizeBytes: 2_097_152,
      },
      'share',
    );

    await renderWithCaps(
      <Actions value={{ act: vi.fn(async () => ({})), answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread-1" items={[minimalPublishItem]} fail={vi.fn()} />
      </Actions>,
    );

    const card = container.querySelector<HTMLElement>('.approval-card')!;
    expect(card.textContent).toContain('brief-99');
    expect(card.textContent).toContain('Public Paste');
    const audienceBadge = card.querySelector<HTMLElement>('[data-audience="anyone_with_link"]')!;
    expect(audienceBadge).not.toBeNull();
    expect(audienceBadge.classList.contains('share-audience-warning')).toBe(true);
    expect(audienceBadge.textContent).toBe('Anyone with the link');
    expect(card.textContent).not.toMatch(/\bPrivate\b/);
    expect(card.querySelector('[data-live-share="true"]')?.textContent).toBe('Live sync');
    expect(card.textContent).toContain('2 MB');
  });

  it('shows "Checking…" while providers load and selects providers[0] (first registered) when provider is omitted', async () => {
    const providerGate = deferred<{ providers: ShareProviderInfo[] }>();
    const unreadyFirstProvider: ShareProviderInfo = {
      ...PUBLIC_LINK_PROVIDER,
      id: 'first-registered',
      label: 'First Registered',
      status: { kind: 'sign_in_required', account: 'first-acct', label: 'First Account' },
    };

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return providerGate.promise;
      return {};
    });

    const omittedProviderItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'brief',
        targetRef: 'brief-101',
      },
      'share',
    );

    await renderWithCaps(
      <Actions value={{ act: vi.fn(async () => ({})), answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread-1" items={[omittedProviderItem]} fail={vi.fn()} />
      </Actions>,
    );

    const card = container.querySelector<HTMLElement>('.approval-card')!;
    // While share_providers is pending, show "Checking…" rather than misleading "Default audience".
    expect(card.textContent).toContain('Checking…');
    expect(card.textContent).not.toContain('Default audience');

    // Resolve with [unreadyFirstProvider, ORG_PROVIDER]: must select providers[0] (not the later ready provider).
    await act(async () => {
      providerGate.resolve({ providers: [unreadyFirstProvider, ORG_PROVIDER] });
      await providerGate.promise;
    });

    expect(card.textContent).toContain('First Registered');
    expect(card.textContent).not.toContain('Team Docs');
    const audienceBadge = card.querySelector<HTMLElement>('[data-audience="anyone_with_link"]')!;
    expect(audienceBadge).not.toBeNull();
    expect(audienceBadge.classList.contains('share-audience-warning')).toBe(true);
    expect(audienceBadge.textContent).toBe('Anyone with the link');
  });

  it('reads only canonical camelCase keys in approvalAsk so conflicting snake_case aliases cannot spoof the approval card', () => {
    const conflictingItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'file',
        target_kind: 'brief',
        targetRef: 'secret.md',
        target_ref: 'public.md',
        provider: 'team-docs',
        providerLabel: 'Team Docs',
        provider_label: 'Spoofed Provider',
        audienceKind: 'emails',
        audience_kind: 'org',
        audienceLabel: '1 invited recipient',
        audience_label: 'Spoofed Org',
        audienceEmails: ['real@example.com'],
        audience_emails: ['decoy@example.com'],
        liveSync: true,
        live_sync: false,
        sizeBytes: 1024,
        size_bytes: 999_999,
      },
      'share',
    );

    expect(approvalAsk(conflictingItem)).toEqual({
      kind: 'share',
      target: 'secret.md',
      targetKind: 'file',
      title: '',
      providerId: 'team-docs',
      providerLabel: 'Team Docs',
      provider: 'Team Docs',
      audience: '1 invited recipient',
      audienceKind: 'emails',
      audienceLabel: '1 invited recipient',
      audienceEmails: ['real@example.com'],
      liveSync: true,
      sizeLabel: '1 KB',
    });

    // Un-enriched raw snake_case keys are ignored rather than misparsed as aliases.
    const rawSnakeOnly = approvalItem(
      {
        op: 'publish',
        target_ref: 'ignored.md',
        audience_emails: ['ignored@example.com'],
      },
      'share',
    );
    const parsed = approvalAsk(rawSnakeOnly);
    expect(parsed.kind).toBe('share');
    if (parsed.kind === 'share') {
      expect(parsed.target).toBe('');
      expect(parsed.audienceEmails).toEqual([]);
    }
  });

  it('renders update-existing and audience-widening disclosure with warning styling in ApprovalPanel', async () => {
    const wideningItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'file',
        targetRef: 'reports/q4.md',
        title: 'Q4 Report',
        provider: 'team-docs',
        providerLabel: 'Team Docs',
        audienceKind: 'org',
        audienceLabel: 'Workspace organization',
        liveSync: false,
        shareId: 'share-existing-1',
        updatesExisting: true,
        existingAudienceKind: 'emails',
        existingAudienceLabel: '1 invited recipient(s)',
        audienceWidens: true,
        approvalNote:
          'Updates an existing share created in another thread; widens audience from 1 invited recipient(s) to Workspace organization',
      },
      'share',
    );

    await renderWithCaps(
      <Actions value={{ act: vi.fn(async () => ({})), answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread-1" items={[wideningItem]} fail={vi.fn()} />
      </Actions>,
    );

    const card = container.querySelector<HTMLElement>('.approval-card')!;
    expect(card.textContent).toContain(
      'Updates an existing share created in another thread; widens audience from 1 invited recipient(s) to Workspace organization',
    );
    expect(card.textContent).toContain('Previously 1 invited recipient(s)');
    const widenBadge = card.querySelector<HTMLElement>('[data-audience-widens="true"]')!;
    expect(widenBadge).not.toBeNull();
    expect(widenBadge.classList.contains('share-audience-warning')).toBe(true);

    // Non-widening update renders without warning class.
    const sameAudienceItem = approvalItem(
      {
        op: 'publish',
        targetKind: 'file',
        targetRef: 'reports/q4.md',
        title: 'Q4 Report',
        provider: 'team-docs',
        providerLabel: 'Team Docs',
        audienceKind: 'emails',
        audienceLabel: '1 invited recipient(s)',
        audienceEmails: ['one@example.com'],
        liveSync: false,
        updatesExisting: true,
        existingAudienceKind: 'emails',
        existingAudienceLabel: '1 invited recipient(s)',
        audienceWidens: false,
        approvalNote: 'Updates an existing share',
      },
      'share',
    );

    await renderWithCaps(
      <Actions value={{ act: vi.fn(async () => ({})), answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread-1" items={[sameAudienceItem]} fail={vi.fn()} />
      </Actions>,
    );

    const secondCard = container.querySelector<HTMLElement>('.approval-card')!;
    const sameBadge = secondCard.querySelector<HTMLElement>('[data-audience-widens="false"]')!;
    expect(sameBadge).not.toBeNull();
    expect(sameBadge.classList.contains('share-audience-warning')).toBe(false);
    expect(secondCard.textContent).not.toContain('Previously');
  });

  it('falls back to generic tool rendering when share_artifact op is not publish', () => {
    const revokeToolItem = approvalItem({
      op: 'revoke',
      id: 'share-123',
    });
    expect(approvalAsk(revokeToolItem)).toEqual({
      kind: 'tool',
      name: 'share artifact',
      fields: [
        ['op', 'revoke'],
        ['id', 'share-123'],
      ],
    });
  });

  it('calls ensure_sign_in before sign_in_begin when signIn is absent from config and skips it when present', async () => {
    const signInProvider: ShareProviderInfo = {
      ...ORG_PROVIDER,
      status: { kind: 'sign_in_required', account: 'team-cloud', label: 'Team Cloud' },
    };
    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') return { providers: [signInProvider] };
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    const callOrder: string[] = [];
    mocks.backend.mockImplementation(async (method) => {
      callOrder.push(`backend:${method}`);
      return { account: 'team-cloud', added: true };
    });
    mocks.invoke.mockImplementation(async (cmd) => {
      callOrder.push(`invoke:${cmd}`);
      return {};
    });

    // 1. Missing from config.signIns -> ensures before sign_in_begin in ActiveSharesSettings.
    await renderWithCaps(
      <KeyConfig value={{ ...defaultConfig, signIns: {} }}>
        <ActiveSharesSettings fail={vi.fn()} />
      </KeyConfig>,
    );
    const settingsSignIn = buttonByText(container, 'Sign in with Team Cloud')!;
    expect(settingsSignIn).toBeDefined();
    await act(async () => {
      settingsSignIn.click();
    });
    expect(callOrder).toEqual(['backend:ensure_sign_in', 'invoke:sign_in_begin']);

    // 2. Present in config.signIns -> skips ensure_sign_in and calls sign_in_begin directly.
    callOrder.length = 0;
    await renderWithCaps(
      <KeyConfig
        value={{
          ...defaultConfig,
          signIns: {
            'team-cloud': {
              name: 'Team Cloud',
              issuer: 'https://auth.example.test',
              clientId: 'client-1',
            },
          },
        }}
      >
        <ActiveSharesSettings fail={vi.fn()} />
      </KeyConfig>,
    );
    const configuredSignIn = buttonByText(container, 'Sign in with Team Cloud')!;
    await act(async () => {
      configuredSignIn.click();
    });
    expect(callOrder).toEqual(['invoke:sign_in_begin']);
  });

  it('offers Forget shares from removed provider confirmation listing URL, audienceLabel, and warning', async () => {
    const removedShareA = makeShare({
      id: 'removed-1',
      provider: 'legacy-host',
      providerLabel: 'Legacy Host',
      title: 'Old Report',
      url: 'https://share.example.test/s/old-1',
      audienceKind: 'org',
      audienceLabel: 'Your organization',
      state: 'pending_revoke',
      providerMissing: true,
    });
    const removedShareB = makeShare({
      id: 'removed-2',
      provider: 'legacy-host',
      providerLabel: 'Legacy Host',
      title: 'Old Diagram',
      url: 'https://share.example.test/s/old-2',
      audienceKind: 'anyone_with_link',
      audienceLabel: 'Anyone with the link',
      state: 'active',
      providerMissing: true,
    });
    let currentShares: ArtifactShare[] = [removedShareA, removedShareB];

    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: currentShares };
      if (op === 'share_forget_removed_provider') {
        currentShares = currentShares.filter((s) => s.provider !== input?.provider);
        return { forgotten: 2 };
      }
      return {};
    });

    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />);

    const forgetBtn = buttonByText(container, 'Forget shares from removed provider')!;
    expect(forgetBtn).toBeDefined();

    // Open confirmation and verify URL, audienceLabel, and exact warning text.
    await act(async () => {
      forgetBtn.click();
    });
    const confirmDialog = container.querySelector<HTMLElement>('[role="alertdialog"]')!;
    expect(confirmDialog).not.toBeNull();
    expect(confirmDialog.textContent).toContain(
      'Remote copies may still be online and must be deleted at the provider.',
    );
    expect(confirmDialog.textContent).toContain('https://share.example.test/s/old-1');
    expect(confirmDialog.textContent).toContain('Your organization');
    expect(confirmDialog.textContent).toContain('https://share.example.test/s/old-2');
    expect(confirmDialog.textContent).toContain('Anyone with the link');

    // Cancel closes confirmation without invoking workflow.
    await act(async () => {
      buttonByText(confirmDialog, 'Cancel')!.click();
    });
    expect(container.querySelector('[role="alertdialog"]')).toBeNull();
    expect(mocks.workflow).not.toHaveBeenCalledWith(
      expect.anything(),
      'share_forget_removed_provider',
      expect.anything(),
    );

    // Reopen and confirm invokes `share_forget_removed_provider({ provider })` and refreshes list.
    await act(async () => {
      buttonByText(container, 'Forget shares from removed provider')!.click();
    });
    await act(async () => {
      buttonByText(
        container.querySelector<HTMLElement>('[role="alertdialog"]')!,
        'Confirm forget',
      )!.click();
    });
    expect(mocks.workflow).toHaveBeenCalledWith('', 'share_forget_removed_provider', {
      provider: 'legacy-host',
    });
    expect(container.querySelector('[role="alertdialog"]')).toBeNull();
    expect(buttonByText(container, 'Forget shares from removed provider')).toBeUndefined();
    expect(container.querySelectorAll('.active-share-row')).toHaveLength(0);
  });
});
