// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { approvalAsk, ApprovalPanel } from '../src/Approval';
import {
  displayAudienceLabel,
  PEER_ARTIFACT_SHARES_CAPABILITY,
  resetArtifactSharesForTest,
  setArtifactShareLiveSync,
  shareHostMode,
  SHARES_CHANGED_EVENT,
  subscribeShareProviderChanges,
  type ArtifactShare,
  type ShareProviderInfo,
  updateArtifactShare,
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

  it('says what revoking does for the links in the list, and for which', async () => {
    const note = 'Deletes the gist. GitHub can keep showing an image for about 5 minutes.';
    const gist = { providerLabel: 'Gist', revokeNote: note };
    const gists = [makeShare({ id: 'share-1', ...gist }), makeShare({ id: 'share-2', ...gist })];
    const notesOf = async (shares: ArtifactShare[]) => {
      mocks.workflow.mockImplementation(async (_threadId, op) => {
        if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
        if (op === 'share_list') return { shares };
        return {};
      });
      resetArtifactSharesForTest();
      await renderWithCaps(<ActiveSharesSettings key={shares.length} fail={vi.fn()} />);
      const notes = [...container.querySelectorAll('.share-revoke-note')];
      return notes.map((shown) => shown.textContent);
    };
    expect(await notesOf(gists)).toEqual([note]);
    const docs = makeShare({ id: 'share-3', providerLabel: 'Team Docs' });
    expect(await notesOf([...gists, docs])).toEqual([
      `Gist: ${note}`,
      "Team Docs: Stops future access immediately; already-downloaded copies aren't affected.",
    ]);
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

  it('shows audience selector only for multi-audience providers, reaches Recipient emails, and sends chosen audience', async () => {
    const multiAudienceProvider: ShareProviderInfo = {
      id: 'team-cloud',
      label: 'Team Cloud',
      audienceKind: 'org',
      audienceLabel: 'Your organization',
      supportedAudiences: [
        { kind: 'org', label: 'Your organization' },
        { kind: 'emails', label: 'Specific people in org' },
      ],
      capabilities: {
        browserUrl: true,
        authGated: true,
        liveUpdates: true,
        offlineDurable: true,
        supportsEmailAcl: true,
      },
      status: { kind: 'ready' },
    };
    const singleAudienceProvider: ShareProviderInfo = {
      ...PUBLIC_LINK_PROVIDER,
      id: 'github-gist',
      label: 'GitHub · Gist',
      supportedAudiences: [{ kind: 'anyone_with_link', label: 'Anyone with the link' }],
    };
    const noEmailAclProvider: ShareProviderInfo = {
      ...ORG_PROVIDER,
      id: 'org-no-acl',
      label: 'Org Only',
      supportedAudiences: [
        { kind: 'org', label: 'Your organization' },
        { kind: 'emails', label: 'Specific people' },
      ],
      capabilities: { ...ORG_PROVIDER.capabilities, supportsEmailAcl: false },
    };
    // ORG_PROVIDER omits `supportedAudiences` (older daemon compatibility).
    const providers = [
      multiAudienceProvider,
      singleAudienceProvider,
      ORG_PROVIDER,
      noEmailAclProvider,
    ];
    let currentShares: ArtifactShare[] = [];

    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers };
      if (op === 'share_list') return { shares: currentShares };
      if (op === 'share_create') {
        const created = makeShare({
          provider: String(input?.provider ?? 'team-cloud'),
          providerLabel: 'Team Cloud',
          audienceKind: (input?.audienceKind as ArtifactShare['audienceKind']) ?? 'org',
          audienceLabel: '2 invited people',
          audienceEmails: (input?.audienceEmails as string[]) ?? [],
        });
        currentShares = [created];
        return { share: created };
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

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;

    // Multi-audience provider renders the Audience selector defaulting to `org`, hiding emails input.
    const audienceSelect = dialog.querySelector<HTMLSelectElement>(
      'select[aria-label="Share audience"]',
    )!;
    expect(audienceSelect).not.toBeNull();
    expect([...audienceSelect.options].map((o) => [o.value, o.textContent])).toEqual([
      ['org', 'Your organization'],
      ['emails', 'Specific people in org'],
    ]);
    expect(audienceSelect.value).toBe('org');
    expect(dialog.querySelector('input[placeholder*="name@example.com"]')).toBeNull();

    // Selecting `emails` updates the badge and makes the Recipient emails field reachable.
    await act(async () => {
      audienceSelect.value = 'emails';
      audienceSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(dialog.querySelector('[data-audience="emails"]')?.textContent).toBe(
      'Specific people in org',
    );
    const emailInput = dialog.querySelector<HTMLInputElement>(
      'input[placeholder*="name@example.com"]',
    )!;
    expect(emailInput).not.toBeNull();

    // Empty emails fail inline without calling share_create.
    await act(async () => {
      buttonByText(dialog, 'Create link')!.click();
    });
    expect(dialog.querySelector('[role="alert"]')?.textContent).toContain('recipient email');
    expect(mocks.workflow).not.toHaveBeenCalledWith(
      expect.anything(),
      'share_create',
      expect.anything(),
    );

    // Switching to single-audience, old-daemon (no supportedAudiences), or supportsEmailAcl:false
    // hides the audience selector and resets selection/emails on return.
    const providerSelect = dialog.querySelector<HTMLSelectElement>(
      'select[aria-label="Share provider"]',
    )!;
    for (const id of ['github-gist', ORG_PROVIDER.id, 'org-no-acl']) {
      await act(async () => {
        providerSelect.value = id;
        providerSelect.dispatchEvent(new Event('change', { bubbles: true }));
      });
      expect(dialog.querySelector('select[aria-label="Share audience"]')).toBeNull();
      expect(dialog.querySelector('input[placeholder*="name@example.com"]')).toBeNull();
    }

    // Switch back to Team Cloud -> resets to default `org`, then choose `emails` and publish.
    await act(async () => {
      providerSelect.value = 'team-cloud';
      providerSelect.dispatchEvent(new Event('change', { bubbles: true }));
    });
    const backAudience = dialog.querySelector<HTMLSelectElement>(
      'select[aria-label="Share audience"]',
    )!;
    expect(backAudience.value).toBe('org');
    await act(async () => {
      backAudience.value = 'emails';
      backAudience.dispatchEvent(new Event('change', { bubbles: true }));
    });
    const restoredInput = dialog.querySelector<HTMLInputElement>(
      'input[placeholder*="name@example.com"]',
    )!;
    expect(restoredInput.value).toBe('');
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        restoredInput,
        'teammate@example.com, reviewer@example.com',
      );
      restoredInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      buttonByText(dialog, 'Create link')!.click();
    });

    expect(mocks.workflow).toHaveBeenCalledWith('thread-1', 'share_create', {
      provider: 'team-cloud',
      targetKind: 'brief',
      targetRef: 'brief-1',
      title: 'Weekly Status Brief',
      liveSync: false,
      audienceKind: 'emails',
      audienceEmails: ['teammate@example.com', 'reviewer@example.com'],
    });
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

  it('lists ready providers read-only with status and supported audiences in ActiveSharesSettings', async () => {
    const readyMulti: ShareProviderInfo = {
      id: 'team-cloud',
      label: 'Team Cloud',
      audienceKind: 'org',
      audienceLabel: 'Your organization',
      supportedAudiences: [
        { kind: 'org', label: 'Your organization' },
        { kind: 'emails', label: 'Specific people in org' },
      ],
      capabilities: {
        browserUrl: true,
        authGated: true,
        liveUpdates: true,
        offlineDurable: true,
        supportsEmailAcl: true,
      },
      status: { kind: 'ready' },
    };
    // Omits supportedAudiences to exercise old-daemon single-audience fallback.
    const readySingleOldDaemon: ShareProviderInfo = {
      ...PUBLIC_LINK_PROVIDER,
      id: 'github-gist',
      label: 'GitHub · Gist',
    };
    const unconfigured: ShareProviderInfo = {
      ...ORG_PROVIDER,
      id: 'unready-prov',
      label: 'Unready Provider',
      status: { kind: 'unconfigured', hint: 'Configure CLI first.' },
    };

    mocks.workflow.mockImplementation(async (_threadId, op) => {
      if (op === 'share_providers') {
        return { providers: [readyMulti, readySingleOldDaemon, unconfigured] };
      }
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />);

    const providersBox = container.querySelector<HTMLElement>('.active-shares-providers')!;
    expect(providersBox).not.toBeNull();

    const cloudRow = providersBox.querySelector<HTMLElement>('[data-share-provider="team-cloud"]')!;
    expect(cloudRow).not.toBeNull();
    expect(cloudRow.textContent).toContain('Team Cloud');
    expect(cloudRow.textContent).toContain('Ready');
    expect(cloudRow.querySelector('[data-audience="org"]')?.textContent).toBe('Your organization');
    expect(cloudRow.querySelector('[data-audience="emails"]')?.textContent).toBe(
      'Specific people in org',
    );
    expect(cloudRow.querySelectorAll('button')).toHaveLength(0);

    const gistRow = providersBox.querySelector<HTMLElement>('[data-share-provider="github-gist"]')!;
    expect(gistRow).not.toBeNull();
    expect(gistRow.textContent).toContain('GitHub · Gist');
    expect(gistRow.textContent).toContain('Ready');
    const gistBadge = gistRow.querySelector<HTMLElement>('[data-audience="anyone_with_link"]')!;
    expect(gistBadge.textContent).toBe('Anyone with the link');
    expect(gistBadge.classList.contains('share-audience-warning')).toBe(true);
    expect(gistRow.querySelectorAll('button')).toHaveLength(0);

    const unreadyRow = providersBox.querySelector<HTMLElement>(
      '[data-share-provider="unready-prov"]',
    )!;
    expect(unreadyRow).not.toBeNull();
    expect(unreadyRow.textContent).toContain('Configure CLI first.');
  });

  it('dedupes BYO destinations out of Active Shares in Settings even against an older daemon without custom metadata', async () => {
    // Old-daemon share_providers payload: no `supportedAudiences` and no `custom` marker.
    const oldDaemonGist: ShareProviderInfo = {
      ...PUBLIC_LINK_PROVIDER,
      id: 'github-gist',
      label: 'GitHub · Gist',
    };
    const oldDaemonByo: ShareProviderInfo = {
      ...ORG_PROVIDER,
      id: 'team-srv',
      label: 'Team Server',
      audienceKind: 'custom',
      audienceLabel: 'Team members',
    };
    const byoView = {
      id: 'team-srv',
      kind: 'http',
      label: 'Team Server',
      url: 'https://share.example.test',
      authHeader: 'Authorization',
      authScheme: 'Bearer',
      authGated: true,
      audienceLabel: 'Team members',
      effectiveAudienceLabel: 'Team members',
      hasSecret: true,
    };

    mocks.workflow.mockImplementation(async (_threadId, op, input) => {
      if (op === 'share_providers') return { providers: [oldDaemonGist, oldDaemonByo] };
      if (op === 'share_list') return { shares: [] };
      if (op === 'share_byo' && input?.action === 'list') return { providers: [byoView] };
      return {};
    });

    Element.prototype.scrollIntoView = vi.fn();

    await renderWithCaps(
      <Settings
        config={defaultConfig}
        configPath="/fixture/config.toml"
        updates={dummyUpdates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page: 'sharing' }}
        sharedClient={false}
        close={vi.fn()}
        fail={vi.fn()}
      />,
    );

    const activeGroup = container.querySelector<HTMLElement>(
      '.settings-group[data-group="Active Shares"]',
    )!;
    const customGroup = container.querySelector<HTMLElement>(
      '.settings-group[data-group="Custom Share Destinations"]',
    )!;
    expect(activeGroup).not.toBeNull();
    expect(customGroup).not.toBeNull();

    // Built-in ready provider appears once in Active Shares (read-only).
    expect(activeGroup.querySelector('[data-share-provider="github-gist"]')).not.toBeNull();
    expect(activeGroup.textContent).toContain('GitHub · Gist');
    expect(activeGroup.textContent).toContain('Ready');

    // BYO destination appears ONLY under Custom Share Destinations, never duplicated in Active Shares.
    expect(activeGroup.querySelector('[data-share-provider="team-srv"]')).toBeNull();
    expect(activeGroup.textContent).not.toContain('Team Server');
    expect(customGroup.querySelector('[data-byo-provider="team-srv"]')).not.toBeNull();
    expect(customGroup.textContent).toContain('Team Server');
    expect(container.textContent?.match(/Team Server/g)).toHaveLength(1);
  });
});

describe('Remote personal-peer artifact sharing', () => {
  function setRemotePeer(opts: {
    id?: string;
    name?: string;
    state?: 'connected' | 'reconnecting' | 'connecting' | 'incompatible';
    data?: 'up' | 'down';
    capabilities?: readonly string[];
    shared?: boolean;
    selfShared?: boolean;
  }) {
    setHostsForTest({
      self: { id: 'host-local', name: 'local-box', ...(opts.selfShared ? { shared: true } : {}) },
      hosts: [
        {
          id: opts.id ?? 'host-remote',
          name: opts.name ?? 'remote-box',
          state: opts.state ?? 'connected',
          ...(opts.data ? { data: opts.data } : {}),
          ...(opts.shared ? { shared: true } : {}),
          daemon: {
            host: opts.id ?? 'host-remote',
            capabilities: [...(opts.capabilities ?? [PEER_ARTIFACT_SHARES_CAPABILITY])],
            ...(opts.shared ? { shared: true } : {}),
          },
        },
      ],
      config: { defaultHost: '', hosts: [] },
    });
  }

  it('resolves every shareHostMode compatibility pair and keeps local sharing working on older local daemons', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    expect(shareHostMode(undefined, [])).toEqual({ kind: 'local' });
    expect(shareHostMode('host-local', [])).toEqual({ kind: 'local' });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_supported',
      host: 'host-remote',
      name: 'remote-box',
    });
    // Hub lacks capability -> legacy
    expect(shareHostMode('host-remote', [])).toEqual({
      kind: 'remote_legacy',
      host: 'host-remote',
      name: 'remote-box',
    });
    // Peer lacks capability -> legacy
    setRemotePeer({ capabilities: [] });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_legacy',
      host: 'host-remote',
      name: 'remote-box',
    });
    // Offline or data-down peer -> remote_offline
    setRemotePeer({ state: 'reconnecting', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_offline',
      host: 'host-remote',
      name: 'remote-box',
    });
    setRemotePeer({
      state: 'connected',
      data: 'down',
      capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY],
    });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_offline',
      host: 'host-remote',
      name: 'remote-box',
    });
    // Incompatible peer -> remote_legacy (needs update, not offline/reconnect)
    setRemotePeer({
      state: 'incompatible',
      capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY],
    });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_legacy',
      host: 'host-remote',
      name: 'remote-box',
    });
    // Shared peer or shared self -> remote_shared
    setRemotePeer({ shared: true, capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_shared',
      host: 'host-remote',
      name: 'remote-box',
    });
    setRemotePeer({ selfShared: true, capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    expect(shareHostMode('host-remote', [PEER_ARTIFACT_SHARES_CAPABILITY])).toEqual({
      kind: 'remote_shared',
      host: 'host-remote',
      name: 'remote-box',
    });

    // Local sharing works with empty hub capabilities and never adds `host` to local payloads.
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    mocks.workflow.mockImplementation(async (_tid, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [] };
      return {};
    });
    await renderWithCaps(
      <ShareTrigger threadId="thread-local" targetKind="brief" targetRef="brief-1" title="B" />,
      [],
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const listCall = mocks.workflow.mock.calls.find(([, op]) => op === 'share_list');
    const provCall = mocks.workflow.mock.calls.find(([, op]) => op === 'share_providers');
    expect(listCall?.[2]).not.toHaveProperty('host');
    expect(provCall?.[2]).toEqual({});
  });

  it('creates (with liveSync at creation), copies, shows Live pill, and revokes a remote personal peer share with host routing', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    let remoteShares: ArtifactShare[] = [];
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: remoteShares };
      if (op === 'share_create') {
        const created = makeShare({
          id: 'remote-share-1',
          host: 'host-remote',
          threadId: 'thread-remote',
          targetKind: 'file',
          targetRef: 'docs/plan.md',
          url: 'https://share.example.test/r/plan',
          liveSync: Boolean(input?.liveSync),
        });
        remoteShares = [created];
        return { share: created };
      }
      if (op === 'share_revoke') {
        const revoked = { ...remoteShares[0], state: 'revoked' as const, liveSync: false };
        remoteShares = [];
        return { share: revoked };
      }
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        host="host-remote"
        threadId="thread-remote"
        targetKind="file"
        targetRef="docs/plan.md"
        cwd="/remote/ws"
        title="plan.md"
      />,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );

    expect(mocks.workflow).toHaveBeenCalledWith('thread-remote', 'share_list', {
      host: 'host-remote',
      targetKind: 'file',
      targetRef: '/remote/ws/docs/plan.md',
    });

    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(mocks.workflow).toHaveBeenCalledWith('thread-remote', 'share_providers', {
      host: 'host-remote',
    });

    // Enable liveSync at creation and click Create link (resolves relative path against cwd and omits caller cwd).
    const liveCheckbox = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => {
      liveCheckbox.click();
    });
    await act(async () => {
      buttonByText(dialog, 'Create link')!.click();
    });

    const createCall = mocks.workflow.mock.calls.find(([, op]) => op === 'share_create')!;
    expect(createCall[0]).toBe('thread-remote');
    expect(createCall[2]).toEqual({
      host: 'host-remote',
      provider: 'team-docs',
      targetKind: 'file',
      targetRef: '/remote/ws/docs/plan.md',
      title: 'plan.md',
      liveSync: true,
      audienceKind: 'org',
    });
    expect(createCall[2]).not.toHaveProperty('cwd');
    expect(mocks.copyText).toHaveBeenCalledWith('https://share.example.test/r/plan');
    expect(container.querySelector('.share-live-pill')).not.toBeNull();

    // Active remote share must NOT expose live-sync checkbox or Update link button.
    expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();
    expect(dialog.textContent).toContain('Ask the agent on remote-box to turn it off.');

    // Revoke forwards `{ id, host: 'host-remote' }`.
    await act(async () => {
      buttonByText(dialog, 'Revoke')!.click();
    });
    expect(mocks.workflow).toHaveBeenCalledWith('thread-remote', 'share_revoke', {
      id: 'remote-share-1',
      host: 'host-remote',
    });
    expect(container.querySelector('.share-live-pill')).toBeNull();
    expect(dialog.textContent).toContain('Link revoked.');
  });

  it('shows agent guidance instead of Update link / Retry sync / Live sync toggle on active remote shares and never calls local-only ops', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const changedSnapshot = makeShare({
      id: 'remote-snap',
      host: 'host-remote',
      threadId: 'thread-remote',
      liveSync: false,
      localChanged: true,
      url: 'https://share.example.test/r/snap',
    });
    const pausedLive = makeShare({
      id: 'remote-paused',
      host: 'host-remote',
      threadId: 'thread-remote',
      targetRef: 'brief-paused',
      liveSync: true,
      liveSyncError: 'Provider timed out',
      url: 'https://share.example.test/r/paused',
    });
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        return {
          shares: input?.targetRef === 'brief-paused' ? [pausedLive] : [changedSnapshot],
        };
      }
      return {};
    });

    await renderWithCaps(
      <ShareTrigger
        host="host-remote"
        threadId="thread-remote"
        targetKind="brief"
        targetRef="brief-1"
        title="Remote Snapshot"
      />,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    let dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain('Ask the agent on remote-box to update this link.');
    expect(dialog.textContent).toContain('Ask the agent on remote-box to turn live sync on.');
    expect(buttonByText(dialog, 'Update link')).toBeUndefined();
    expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();

    // Re-render for paused live sync remote share.
    await renderWithCaps(
      <ShareTrigger
        host="host-remote"
        threadId="thread-remote"
        targetKind="brief"
        targetRef="brief-paused"
        title="Paused Live"
      />,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain(
      'Live sync paused on remote-box: Provider timed out. Ask the agent on remote-box to retry sync.',
    );
    expect(buttonByText(dialog, 'Retry sync')).toBeUndefined();
    expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();

    // Direct helper guard rejects remote live-sync without issuing RPCs.
    const callsBefore = mocks.workflow.mock.calls.length;
    await expect(setArtifactShareLiveSync(changedSnapshot, true)).rejects.toThrow(
      'Ask the agent on remote-box to change live sync for this link.',
    );
    expect(mocks.workflow.mock.calls).toHaveLength(callsBefore);
    expect(
      mocks.workflow.mock.calls.some(
        ([, op]) => op === 'share_update' || op === 'share_set_live_sync',
      ),
    ).toBe(false);
  });

  it('routes remote sign_in_required to Settings → Hosts (never local sign_in_begin), refreshes on host-models, and handles offline/shared/legacy with zero RPCs', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    let remoteProvider: ShareProviderInfo = {
      ...ORG_PROVIDER,
      status: { kind: 'sign_in_required', account: 'acme', label: 'Acme' },
    };
    mocks.workflow.mockImplementation(async (_tid, op) => {
      if (op === 'share_providers') return { providers: [remoteProvider] };
      if (op === 'share_list') return { shares: [] };
      return {};
    });
    const onOpenSettings = vi.fn();

    await renderWithCaps(
      <ShareTrigger
        host="host-remote"
        threadId="thread-remote"
        targetKind="brief"
        targetRef="brief-signin"
        title="Sign-in Brief"
      />,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
      onOpenSettings,
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    expect(dialog.textContent).toContain('Sign remote-box in to Acme in Settings → Hosts');
    expect(buttonByText(dialog, 'Sign in with Acme')).toBeUndefined();

    // Remote provider flips to ready while the popover stays OPEN -> `river-pilot-host-models`
    // must trigger a fresh `share_providers` call and update the open popover in place.
    remoteProvider = ORG_PROVIDER;
    mocks.workflow.mockClear();
    await act(async () => {
      emitEvent('river-pilot-host-models', { host: 'host-remote' });
    });
    expect(mocks.workflow).toHaveBeenCalledWith('thread-remote', 'share_providers', {
      host: 'host-remote',
    });
    expect(buttonByText(dialog, 'Create link')).toBeDefined();

    // Re-switch to sign_in_required and verify clicking "Settings → Hosts" routes to hosts page
    // without calling local sign_in_begin or ensure_sign_in.
    remoteProvider = {
      ...ORG_PROVIDER,
      status: { kind: 'sign_in_required', account: 'acme', label: 'Acme' },
    };
    await act(async () => {
      emitEvent('river-pilot-host-models', { host: 'host-remote' });
    });
    const hostsBtn = buttonByText(dialog, 'Settings → Hosts')!;
    expect(hostsBtn).toBeDefined();
    await act(async () => {
      hostsBtn.click();
    });
    expect(onOpenSettings).toHaveBeenCalledWith({ page: 'hosts' });
    expect(mocks.invoke).not.toHaveBeenCalledWith('sign_in_begin', expect.anything());
    expect(mocks.backend).not.toHaveBeenCalledWith('ensure_sign_in', expect.anything());

    // Offline, shared, and legacy remote hosts issue ZERO workflow RPCs.
    for (const [opts, expectedText] of [
      [
        { state: 'reconnecting' as const, capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] },
        'remote-box is offline. Reconnect it to share this.',
      ],
      [
        { shared: true, capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] },
        "Sharing isn't available for shared computers.",
      ],
      [{ capabilities: [] }, 'Ask the agent on remote-box to share this'],
    ] as const) {
      await act(async () => {
        root.render(null);
      });
      resetArtifactSharesForTest();
      mocks.workflow.mockClear();
      setRemotePeer(opts);
      await renderWithCaps(
        <ShareTrigger
          key={expectedText}
          host="host-remote"
          threadId="thread-remote"
          targetKind="brief"
          targetRef="brief-gated"
          title="Gated"
        />,
        [PEER_ARTIFACT_SHARES_CAPABILITY],
      );
      await act(async () => {
        container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
      });
      const gatedDialog = document.body.querySelector<HTMLElement>('.share-popover')!;
      expect(gatedDialog.textContent).toContain(expectedText);
      expect(mocks.workflow).not.toHaveBeenCalled();
    }
  });

  it('renders per-computer ActiveSharesSettings across local, online, offline, legacy, failing, and shared computers with isolated refresh and Retry', async () => {
    setHostsForTest({
      self: { id: 'host-local', name: 'local-box' },
      hosts: [
        {
          id: 'host-remote',
          name: 'alpha-vm',
          state: 'connected',
          daemon: { host: 'host-remote', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] },
        },
        {
          id: 'host-flaky',
          name: 'beta-vm',
          state: 'connected',
          daemon: { host: 'host-flaky', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] },
        },
        {
          id: 'host-legacy',
          name: 'gamma-vm',
          state: 'connected',
          daemon: { host: 'host-legacy', capabilities: [] },
        },
        {
          id: 'host-offline',
          name: 'delta-vm',
          state: 'reconnecting',
          daemon: { host: 'host-offline', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] },
        },
        {
          id: 'host-shared',
          name: 'shared-team-box',
          state: 'connected',
          shared: true,
          daemon: {
            host: 'host-shared',
            shared: true,
            capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY],
          },
        },
      ],
      config: { defaultHost: '', hosts: [] },
    });

    const localShare = makeShare({
      id: 'local-s1',
      host: 'host-local',
      title: 'Local Brief',
      url: 'https://share.example.test/l/1',
    });
    let alphaShares: ArtifactShare[] = [
      makeShare({
        id: 'alpha-s1',
        host: 'host-remote',
        threadId: 'thread-alpha',
        title: 'Alpha Live Brief',
        liveSync: true,
        liveSyncError: 'Network blip',
        url: 'https://share.example.test/a/1',
      }),
      makeShare({
        id: 'alpha-removed',
        host: 'host-remote',
        threadId: 'thread-alpha',
        title: 'Alpha Orphaned Share',
        provider: 'old-byo',
        providerMissing: true,
        liveSync: false,
        url: 'https://share.example.test/a/old',
      }),
    ];
    let betaShouldFail = true;
    const betaRecoveredShare = makeShare({
      id: 'beta-s1',
      host: 'host-flaky',
      threadId: 'thread-beta',
      title: 'Beta Recovered Brief',
      url: 'https://share.example.test/b/1',
    });

    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [localShare] };
        if (input.host === 'host-remote') return { shares: alphaShares };
        if (input.host === 'host-flaky') {
          if (betaShouldFail) throw new Error('beta unreachable');
          return { shares: [betaRecoveredShare] };
        }
        throw new Error(`unexpected share_list host: ${String(input.host)}`);
      }
      if (op === 'share_revoke' && input?.host === 'host-remote' && input?.id === 'alpha-s1') {
        const revoked = { ...alphaShares[0], state: 'revoked' as const, liveSync: false };
        alphaShares = alphaShares.slice(1);
        return { share: revoked };
      }
      return {};
    });

    const byoSpy = vi.fn();
    const unsubByo = subscribeShareProviderChanges(byoSpy);

    try {
      await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
        PEER_ARTIFACT_SHARES_CAPABILITY,
      ]);

      // Shared computer is excluded completely and receives zero RPCs.
      expect(container.querySelector('[data-share-host="host-shared"]')).toBeNull();
      expect(container.textContent).not.toContain('shared-team-box');

      // Local computer renders first with its share.
      const groups = [...container.querySelectorAll<HTMLElement>('.active-shares-host-group')];
      expect(groups[0].dataset.shareHost).toBe('host-local');
      expect(groups[0].textContent).toContain('local-box');
      expect(groups[0].textContent).toContain('Local Brief');

      // Online supported peer (alpha-vm): renders shares, no Retry sync, no Forget button.
      const alphaGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
      expect(alphaGroup.textContent).toContain('Alpha Live Brief');
      expect(alphaGroup.textContent).toContain('ask the agent on alpha-vm to retry sync.');
      expect(buttonByText(alphaGroup, 'Retry sync')).toBeUndefined();
      expect(alphaGroup.textContent).toContain(
        'Provider removed on alpha-vm — forget its shares directly on alpha-vm.',
      );
      expect(buttonByText(alphaGroup, 'Forget shares from removed provider')).toBeUndefined();

      // Offline & legacy peers show unavailable copy and receive ZERO RPCs.
      const offlineGroup = container.querySelector<HTMLElement>(
        '[data-share-host="host-offline"]',
      )!;
      expect(offlineGroup.textContent).toContain(
        'Offline — unavailable until delta-vm reconnects.',
      );
      const legacyGroup = container.querySelector<HTMLElement>('[data-share-host="host-legacy"]')!;
      expect(legacyGroup.textContent).toContain(
        'Unavailable — update River Pilot on gamma-vm to view and manage its shared links here.',
      );
      expect(
        mocks.workflow.mock.calls.some(
          ([, , input]) =>
            input?.host === 'host-offline' ||
            input?.host === 'host-legacy' ||
            input?.host === 'host-shared',
        ),
      ).toBe(false);

      // Failing peer (beta-vm) shows isolated error + Retry without breaking local or alpha-vm.
      const betaGroup = container.querySelector<HTMLElement>('[data-share-host="host-flaky"]')!;
      expect(betaGroup.textContent).toContain(
        "Couldn't load shared links from beta-vm: beta unreachable",
      );
      betaShouldFail = false;
      await act(async () => {
        buttonByText(betaGroup, 'Retry')!.click();
      });
      expect(betaGroup.textContent).toContain('Beta Recovered Brief');

      // Revoking an alpha-vm share routes `{ id, host: 'host-remote' }`.
      const alphaRow = alphaGroup.querySelector<HTMLElement>('[data-share-id="alpha-s1"]')!;
      await act(async () => {
        buttonByText(alphaRow, 'Revoke')!.click();
      });
      expect(mocks.workflow).toHaveBeenCalledWith('thread-alpha', 'share_revoke', {
        id: 'alpha-s1',
        host: 'host-remote',
      });
      expect(alphaGroup.querySelector('[data-share-id="alpha-s1"]')).toBeNull();

      // Remote providerId change event refreshes ONLY host-remote and NEVER notifies local BYO listeners.
      mocks.workflow.mockClear();
      await act(async () => {
        emitEvent(SHARES_CHANGED_EVENT, {
          host: 'host-remote',
          shareId: 'alpha-removed',
          providerId: 'old-byo',
        });
      });
      expect(byoSpy).not.toHaveBeenCalled();
      expect(
        mocks.workflow.mock.calls.filter(([, op, input]) => op === 'share_list' && !input?.host),
      ).toHaveLength(0);
      expect(
        mocks.workflow.mock.calls.filter(
          ([, op, input]) => op === 'share_list' && input?.host === 'host-remote',
        ).length,
      ).toBeGreaterThan(0);
    } finally {
      unsubByo();
    }
  });

  it('isolates local and remote ShareTrigger caches when both computers share the same targetRef and cwd', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const localFileShare = makeShare({
      id: 'share-local-file',
      host: 'host-local',
      threadId: 'thread-local',
      targetKind: 'file',
      targetRef: 'docs/spec.md',
      url: 'https://share.example.test/local/spec',
      liveSync: false,
    });
    const remoteFileShare = makeShare({
      id: 'share-remote-file',
      host: 'host-remote',
      threadId: 'thread-remote',
      targetKind: 'file',
      targetRef: 'docs/spec.md',
      url: 'https://share.example.test/remote/spec',
      liveSync: true,
    });
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        return { shares: input?.host === 'host-remote' ? [remoteFileShare] : [localFileShare] };
      }
      return {};
    });

    await renderWithCaps(
      <div>
        <div data-local-box="">
          <ShareTrigger
            threadId="thread-local"
            targetKind="file"
            targetRef="docs/spec.md"
            cwd="/repo"
            title="spec.md"
          />
        </div>
        <div data-remote-box="">
          <ShareTrigger
            host="host-remote"
            threadId="thread-remote"
            targetKind="file"
            targetRef="docs/spec.md"
            cwd="/repo"
            title="spec.md"
          />
        </div>
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );

    // Local has snapshot (no Live pill), remote has liveSync (shows Live pill).
    expect(container.querySelector('[data-local-box] .share-live-pill')).toBeNull();
    expect(container.querySelector('[data-remote-box] .share-live-pill')).not.toBeNull();

    // Opening local popover shows local URL; opening remote popover shows remote URL.
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-local-box] button[aria-label="Share"]')!
        .click();
    });
    expect(
      document.body.querySelector<HTMLInputElement>('.share-popover .share-url-input')?.value,
    ).toBe('https://share.example.test/local/spec');
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-local-box] button[aria-label="Share"]')!
        .click();
    });

    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('[data-remote-box] button[aria-label="Share"]')!
        .click();
    });
    expect(
      document.body.querySelector<HTMLInputElement>('.share-popover .share-url-input')?.value,
    ).toBe('https://share.example.test/remote/spec');
  });

  it('evicts cached remote shares and drops stale in-flight fetches when a thread becomes withheld (threadDeleted without thread_flag:private)', async () => {
    // Peer advertises `peer_artifact_shares` WITHOUT `thread_flag:private`: when a thread flips
    // private on the owner, PeerFlagFilter emits `river-pilot-event` (`kind: 'threadDeleted'`)
    // and suppresses subsequent share-change events for that thread.
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const withheldShare = makeShare({
      id: 'share-secret-thread',
      host: 'host-remote',
      threadId: 'thread-secret',
      targetKind: 'brief',
      targetRef: 'brief-secret',
      title: 'Confidential Q4 Plan',
      audienceKind: 'emails',
      audienceLabel: 'Specific people',
      audienceEmails: ['exec@example.com'],
      liveSync: true,
      url: 'https://share.example.test/r/secret',
    });
    const publicShare = makeShare({
      id: 'share-public-thread',
      host: 'host-remote',
      threadId: 'thread-public',
      targetKind: 'brief',
      targetRef: 'brief-public',
      title: 'Public Release Notes',
      liveSync: false,
      url: 'https://share.example.test/r/public',
    });
    let pendingList: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [] };
        if (pendingList) return pendingList.promise;
        if (input.targetRef === 'brief-secret') return { shares: [withheldShare] };
        return { shares: [withheldShare, publicShare] };
      }
      return {};
    });

    await renderWithCaps(
      <div>
        <ShareTrigger
          host="host-remote"
          threadId="thread-secret"
          targetKind="brief"
          targetRef="brief-secret"
          title="Confidential Q4 Plan"
        />
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );

    const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).toContain('Confidential Q4 Plan');
    expect(remoteGroup.textContent).toContain('Public Release Notes');
    expect(container.querySelector('.share-trigger-group .share-live-pill')).not.toBeNull();

    // Start a pre-withhold background refresh, then deliver `threadDeleted` (without top-level
    // `host`, matching real `river-pilot-event` payloads) BEFORE it resolves.
    let postWithholdCalls = 0;
    pendingList = deferred<{ shares: ArtifactShare[] }>();
    await act(async () => {
      emitEvent(SHARES_CHANGED_EVENT, { host: 'host-remote', shareId: 'share-public-thread' });
    });

    const stalePending = pendingList;
    pendingList = null;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [] };
        postWithholdCalls += 1;
        return { shares: input.targetRef === 'brief-secret' ? [] : [publicShare] };
      }
      return {};
    });

    await act(async () => {
      emitEvent('river-pilot-event', {
        kind: 'threadDeleted',
        threadId: 'thread-secret',
      });
    });

    // Withheld thread's share title, recipients, and Live pill are evicted immediately.
    expect(remoteGroup.textContent).not.toContain('Confidential Q4 Plan');
    expect(remoteGroup.innerHTML).not.toContain('exec@example.com');
    expect(remoteGroup.querySelector('[data-share-id="share-secret-thread"]')).toBeNull();
    expect(container.querySelector('.share-trigger-group .share-live-pill')).toBeNull();
    expect(remoteGroup.textContent).toContain('Public Release Notes');
    expect(postWithholdCalls).toBeGreaterThan(0);

    // Late resolution of the pre-withhold in-flight share_list MUST be dropped (never re-inserted).
    await act(async () => {
      stalePending.resolve({ shares: [withheldShare, publicShare] });
      await Promise.resolve();
    });
    expect(remoteGroup.textContent).not.toContain('Confidential Q4 Plan');
    expect(remoteGroup.querySelector('[data-share-id="share-secret-thread"]')).toBeNull();
    expect(remoteGroup.textContent).toContain('Public Release Notes');
  });

  it('rejects late remote share_create replies after thread withdrawal without caching or copying withdrawn metadata', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const createGate = deferred<{ share: ArtifactShare }>();
    mocks.workflow.mockImplementation(async (_tid, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [] };
      if (op === 'share_create') return createGate.promise;
      return {};
    });

    await renderWithCaps(
      <div>
        <ShareTrigger
          host="host-remote"
          threadId="thread-race"
          targetKind="brief"
          targetRef="brief-race"
          title="Secret Draft"
        />
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('.share-popover')!;
    await act(async () => {
      buttonByText(dialog, 'Create link')!.click();
    });

    // Thread becomes private/withheld BEFORE the remote share_create reply returns.
    await act(async () => {
      emitEvent('river-pilot-event', { kind: 'threadDeleted', threadId: 'thread-race' });
    });

    await act(async () => {
      createGate.resolve({
        share: makeShare({
          id: 'share-late-create',
          host: 'host-remote',
          threadId: 'thread-race',
          targetKind: 'brief',
          targetRef: 'brief-race',
          title: 'Secret Draft',
          audienceKind: 'emails',
          audienceLabel: 'Specific people',
          audienceEmails: ['vip@example.com'],
          url: 'https://share.example.test/r/leaked',
        }),
      });
      await Promise.resolve();
    });

    // Late create reply must NOT be copied, cached, or surfaced in Active Shares.
    expect(mocks.copyText).not.toHaveBeenCalled();
    const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).not.toContain('Secret Draft');
    expect(remoteGroup.innerHTML).not.toContain('vip@example.com');
    expect(remoteGroup.querySelector('[data-share-id="share-late-create"]')).toBeNull();
    expect(dialog.textContent).toContain('This thread is no longer available for sharing.');
  });

  it('keeps withdrawn remote shares evicted when an in-flight share_revoke settles late (success or error)', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    for (const mode of ['resolve', 'reject'] as const) {
      await act(async () => {
        root.render(null);
      });
      resetArtifactSharesForTest();
      mocks.workflow.mockReset();

      const targetShare = makeShare({
        id: `share-rev-${mode}`,
        host: 'host-remote',
        threadId: `thread-rev-${mode}`,
        targetKind: 'brief',
        targetRef: `brief-rev-${mode}`,
        title: `Revoking ${mode} Secret`,
        audienceKind: 'emails',
        audienceLabel: 'Specific people',
        audienceEmails: ['board@example.com'],
        url: `https://share.example.test/r/rev-${mode}`,
      });
      const revokeGate = deferred<{ share: ArtifactShare }>();
      let blockFollowupList: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
      mocks.workflow.mockImplementation(async (_tid, op, input) => {
        if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
        if (op === 'share_list') {
          if (!input?.host) return { shares: [] };
          if (blockFollowupList) return blockFollowupList.promise;
          return { shares: [targetShare] };
        }
        if (op === 'share_revoke') return revokeGate.promise;
        return {};
      });

      await renderWithCaps(
        <div>
          <ActiveSharesSettings fail={vi.fn()} />
        </div>,
        [PEER_ARTIFACT_SHARES_CAPABILITY],
      );
      const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
      expect(remoteGroup.textContent).toContain(`Revoking ${mode} Secret`);

      // Click Revoke (leaves share_revoke in flight), then withdraw the thread mid-flight.
      const row = remoteGroup.querySelector<HTMLElement>(`[data-share-id="share-rev-${mode}"]`)!;
      await act(async () => {
        buttonByText(row, 'Revoke')!.click();
      });
      blockFollowupList = deferred<{ shares: ArtifactShare[] }>();
      await act(async () => {
        emitEvent('river-pilot-event', {
          kind: 'threadDeleted',
          threadId: `thread-rev-${mode}`,
        });
      });
      expect(remoteGroup.querySelector(`[data-share-id="share-rev-${mode}"]`)).toBeNull();

      // Settling the late revoke (either pending_revoke reply or error rollback) must NOT restore
      // the evicted share into `sharesById`, while ActiveSharesSettings stays mounted at the same
      // tree position (so `detachEvents` never runs) and follow-up share_list queries stay pending.
      await act(async () => {
        if (mode === 'resolve') {
          revokeGate.resolve({
            share: { ...targetShare, state: 'pending_revoke', liveSync: false },
          });
        } else {
          revokeGate.reject(new Error('Not available on this host'));
        }
        await Promise.resolve();
      });
      await renderWithCaps(
        <div>
          <ActiveSharesSettings fail={vi.fn()} />
          <ShareTrigger
            host="host-remote"
            threadId={`thread-rev-${mode}`}
            targetKind="brief"
            targetRef={`brief-rev-${mode}`}
            title={`Revoking ${mode} Secret`}
          />
        </div>,
        [PEER_ARTIFACT_SHARES_CAPABILITY],
      );
      const triggerBtn = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
      expect(triggerBtn.classList.contains('active')).toBe(false);
      expect(triggerBtn.title).toBe('Share brief link');
      expect(container.querySelector(`[data-share-id="share-rev-${mode}"]`)).toBeNull();
      expect(container.textContent).not.toContain(`Revoking ${mode} Secret`);
      expect(container.innerHTML).not.toContain('board@example.com');
    }
  });

  it('keeps a withdrawn remote share evicted when an in-flight share_update settles late', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const share = makeShare({
      id: 'share-late-update',
      host: 'host-remote',
      threadId: 'thread-late-update',
      targetKind: 'brief',
      targetRef: 'brief-late-update',
      title: 'Late Update Secret',
    });
    const reply = deferred<{ share: ArtifactShare }>();
    let blockedList: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [] };
        return blockedList ? blockedList.promise : { shares: [share] };
      }
      return op === 'share_update' ? reply.promise : {};
    });
    await renderWithCaps(
      <div>
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    expect(container.textContent).toContain('Late Update Secret');

    const update = updateArtifactShare(share);
    blockedList = deferred<{ shares: ArtifactShare[] }>();
    await act(async () => {
      emitEvent('river-pilot-event', { kind: 'threadDeleted', threadId: share.threadId });
    });
    await act(async () => {
      reply.resolve({ share });
      await update;
    });
    // A view that has no answer of its own yet falls back to what is cached.
    await renderWithCaps(
      <div>
        <ActiveSharesSettings fail={vi.fn()} />
        <ShareTrigger
          host="host-remote"
          threadId="thread-late-update"
          targetKind="brief"
          targetRef="brief-late-update"
          title="Report"
        />
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!;
    expect(trigger.title).toBe('Share brief link');
    expect(container.textContent).not.toContain('Late Update Secret');
  });

  it('clears cached remote shares on river-pilot-resync while views stay mounted under delayed or failing refreshes', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const remoteSecret = makeShare({
      id: 'share-resync-secret',
      host: 'host-remote',
      threadId: 'thread-resync-secret',
      title: 'Board Compensation Draft',
      audienceKind: 'emails',
      audienceLabel: 'Specific people',
      audienceEmails: ['cfo@example.com'],
      url: 'https://share.example.test/r/comp',
    });
    let delayedResyncList: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
    let failResyncList = false;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [] };
        if (delayedResyncList) return delayedResyncList.promise;
        if (failResyncList) throw new Error('resync fetch failed');
        return { shares: [remoteSecret] };
      }
      return {};
    });

    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
      PEER_ARTIFACT_SHARES_CAPABILITY,
    ]);
    const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).toContain('Board Compensation Draft');

    // Resync with a delayed refresh: cached withdrawn metadata clears immediately while mounted.
    delayedResyncList = deferred<{ shares: ArtifactShare[] }>();
    await act(async () => {
      emitEvent('river-pilot-resync', {});
    });
    expect(remoteGroup.textContent).toContain('Loading shared links on remote-box…');
    expect(remoteGroup.textContent).not.toContain('Board Compensation Draft');
    expect(remoteGroup.innerHTML).not.toContain('cfo@example.com');
    expect(remoteGroup.querySelector('[data-share-id="share-resync-secret"]')).toBeNull();

    // Resync with a failing refresh: error renders and cached share never returns.
    delayedResyncList = null;
    failResyncList = true;
    await act(async () => {
      emitEvent('river-pilot-resync', {});
    });
    expect(remoteGroup.textContent).toContain(
      "Couldn't load shared links from remote-box: resync fetch failed",
    );
    expect(remoteGroup.textContent).not.toContain('Board Compensation Draft');
    expect(remoteGroup.innerHTML).not.toContain('cfo@example.com');
  });

  it('clears cached remote shares when all share subscribers unmount so a missed withdrawal never resurfaces on remount', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const remoteSecret = makeShare({
      id: 'share-unmount-secret',
      host: 'host-remote',
      threadId: 'thread-unmount-secret',
      title: 'Private Acquisition Memo',
      audienceKind: 'emails',
      audienceLabel: 'Specific people',
      audienceEmails: ['counsel@example.com'],
      url: 'https://share.example.test/r/memo',
    });
    let failRemoteList = false;
    let delayedRemoteList: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [] };
        if (delayedRemoteList) return delayedRemoteList.promise;
        if (failRemoteList) throw new Error('peer offline');
        return { shares: [remoteSecret] };
      }
      return {};
    });

    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
      PEER_ARTIFACT_SHARES_CAPABILITY,
    ]);
    expect(container.textContent).toContain('Private Acquisition Memo');

    // Unmount all share views (detaches event listeners); withdrawal happens while unmounted.
    await act(async () => {
      root.render(null);
    });
    emitEvent('river-pilot-event', {
      kind: 'threadDeleted',
      threadId: 'thread-unmount-secret',
    });

    // Remount with a delayed refresh: must show loading, NOT stale cached withdrawn metadata.
    delayedRemoteList = deferred<{ shares: ArtifactShare[] }>();
    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
      PEER_ARTIFACT_SHARES_CAPABILITY,
    ]);
    let remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).toContain('Loading shared links on remote-box…');
    expect(remoteGroup.textContent).not.toContain('Private Acquisition Memo');
    expect(remoteGroup.innerHTML).not.toContain('counsel@example.com');
    expect(remoteGroup.querySelector('[data-share-id="share-unmount-secret"]')).toBeNull();

    // Unmount again and remount with a failing refresh: error renders, stale share never reappears.
    delayedRemoteList = null;
    failRemoteList = true;
    await act(async () => {
      root.render(null);
    });
    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
      PEER_ARTIFACT_SHARES_CAPABILITY,
    ]);
    remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).toContain(
      "Couldn't load shared links from remote-box: peer offline",
    );
    expect(remoteGroup.textContent).not.toContain('Private Acquisition Memo');
    expect(remoteGroup.innerHTML).not.toContain('counsel@example.com');
  });

  it('preserves local pending_revoke and removed-provider Forget controls on private local thread updates, and re-fetches remote background refreshes interrupted by unrelated private threads', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    const localPendingRemoved = makeShare({
      id: 'local-pending-removed',
      host: 'host-local',
      threadId: 'thread-local-priv',
      title: 'Local Private Pending Revoke',
      provider: 'removed-prov',
      providerMissing: true,
      state: 'pending_revoke',
      liveSync: false,
      url: 'https://share.example.test/l/pending',
    });
    const remoteA = makeShare({
      id: 'remote-a',
      host: 'host-remote',
      threadId: 'thread-remote-a',
      title: 'Alpha Share',
      url: 'https://share.example.test/r/a',
    });
    const remoteB = makeShare({
      id: 'remote-b',
      host: 'host-remote',
      threadId: 'thread-remote-b',
      title: 'Beta New Share',
      url: 'https://share.example.test/r/b',
    });

    let remoteShares: ArtifactShare[] = [remoteA];
    let heldRefresh: ReturnType<typeof deferred<{ shares: ArtifactShare[] }>> | null = null;
    mocks.workflow.mockImplementation(async (_tid, op, input) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') {
        if (!input?.host) return { shares: [localPendingRemoved] };
        if (heldRefresh) {
          const gate = heldRefresh;
          heldRefresh = null;
          return gate.promise;
        }
        return { shares: remoteShares };
      }
      return {};
    });

    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, [
      PEER_ARTIFACT_SHARES_CAPABILITY,
    ]);

    const localGroup = container.querySelector<HTMLElement>('[data-share-host="host-local"]')!;
    const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(localGroup.textContent).toContain('Local Private Pending Revoke');
    expect(buttonByText(localGroup, 'Forget shares from removed provider')).toBeDefined();
    expect(remoteGroup.textContent).toContain('Alpha Share');

    // Renaming a local private thread emits a `thread` event with `flags: ['private']`:
    // local pending_revoke share and Forget button MUST stay intact.
    await act(async () => {
      emitEvent('river-pilot-event', {
        kind: 'thread',
        threadId: 'thread-local-priv',
        thread: {
          id: 'thread-local-priv',
          host: 'host-local',
          flags: ['private'],
        },
      });
    });
    expect(localGroup.textContent).toContain('Local Private Pending Revoke');
    expect(localGroup.querySelector('[data-share-id="local-pending-removed"]')).not.toBeNull();
    expect(buttonByText(localGroup, 'Forget shares from removed provider')).toBeDefined();

    // Start a remote background refresh (already loaded -> loading === false), then deliver an
    // unrelated private-thread update: the stale refresh is dropped AND a fresh re-fetch brings B.
    remoteShares = [remoteA, remoteB];
    const staleRefresh = deferred<{ shares: ArtifactShare[] }>();
    heldRefresh = staleRefresh;
    await act(async () => {
      emitEvent(SHARES_CHANGED_EVENT, { host: 'host-remote', shareId: 'remote-b' });
    });
    await act(async () => {
      emitEvent('river-pilot-event', {
        kind: 'thread',
        threadId: 'thread-unrelated-private',
        thread: { id: 'thread-unrelated-private', flags: ['private'] },
      });
    });
    await act(async () => {
      staleRefresh.resolve({ shares: [remoteA] });
      await Promise.resolve();
    });
    expect(remoteGroup.textContent).toContain('Alpha Share');
    expect(remoteGroup.textContent).toContain('Beta New Share');

    // Repeated private-thread events when NO remote fetch is in flight trigger ZERO extra RPCs.
    mocks.workflow.mockClear();
    await act(async () => {
      emitEvent('river-pilot-event', {
        kind: 'thread',
        threadId: 'thread-unrelated-private',
        thread: { id: 'thread-unrelated-private', flags: ['private'] },
      });
    });
    expect(mocks.workflow).not.toHaveBeenCalled();
  });

  it('refreshes remote providers and shares when hostEpoch increments on reconnect and shows local-update guidance when hub lacks capability', async () => {
    setRemotePeer({ capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    mocks.workflow.mockImplementation(async (_tid, op) => {
      if (op === 'share_providers') return { providers: [ORG_PROVIDER] };
      if (op === 'share_list') return { shares: [] };
      return {};
    });

    await renderWithCaps(
      <div>
        <ShareTrigger
          host="host-remote"
          threadId="thread-remote"
          targetKind="brief"
          targetRef="brief-reconnect"
          title="Reconnect Brief"
        />
        <ActiveSharesSettings fail={vi.fn()} />
      </div>,
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    );
    await act(async () => {
      container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click();
    });
    mocks.workflow.mockClear();

    // Fast disconnect + reconnect batched inside one act bumps hostEpoch('host-remote') without unmounting.
    await act(async () => {
      setRemotePeer({ state: 'reconnecting', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
      setRemotePeer({ state: 'connected', capabilities: [PEER_ARTIFACT_SHARES_CAPABILITY] });
    });

    expect(
      mocks.workflow.mock.calls.some(
        ([, op, input]) => op === 'share_providers' && input?.host === 'host-remote',
      ),
    ).toBe(true);
    expect(
      mocks.workflow.mock.calls.some(
        ([, op, input]) => op === 'share_list' && input?.host === 'host-remote',
      ),
    ).toBe(true);

    // Local hub lacking `peer_artifact_shares` renders the local-update message with zero remote RPCs.
    await act(async () => {
      root.render(null);
    });
    resetArtifactSharesForTest();
    mocks.workflow.mockClear();
    await renderWithCaps(<ActiveSharesSettings fail={vi.fn()} />, []);
    const remoteGroup = container.querySelector<HTMLElement>('[data-share-host="host-remote"]')!;
    expect(remoteGroup.textContent).toContain(
      'Unavailable — update River Pilot on this computer to manage shared links on remote-box.',
    );
    expect(mocks.workflow.mock.calls.some(([, , input]) => input?.host === 'host-remote')).toBe(
      false,
    );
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
