// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { listen } from '@tauri-apps/api/event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { runAction } from '../src/keys';
import { createNavigation, NavigationContext } from '../src/navigation';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Artifact, type Config, type Thread } from '../src/types';
import { OPEN_WORKSPACE_DOCUMENT } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn(() => new Promise(() => {})),
  act: vi.fn(() => new Promise(() => {})),
  isLinkError: () => false,
}));

const thread: Thread = {
  id: 'owner',
  title: 'Owner',
  cwd: '/repo',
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

let container: HTMLDivElement;
let root: Root;

async function render() {
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[]}
        threads={[thread]}
        reveal={() => {}}
        thread={thread}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  localStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('styles brief tabs with --brief (not --warning) before and after loading, in light and dark themes', async () => {
  const briefArtifact: Artifact = {
    id: 'brief-loaded',
    threadId: thread.id,
    kind: 'brief',
    title: 'Loaded brief',
    summary: 'Findings',
    text: '# Findings',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  const planArtifact: Artifact = {
    id: 'plan-loaded',
    threadId: thread.id,
    kind: 'plan',
    title: 'Loaded plan',
    summary: 'Steps',
    text: '# Steps',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  const listedBrief = {
    id: 'brief-listed',
    threadId: thread.id,
    kind: 'brief' as const,
    title: 'Listed brief',
    summary: 'From index',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plan' && id === briefArtifact.id) return Promise.resolve(briefArtifact);
    if (operation === 'plan' && id === planArtifact.id) return Promise.resolve(planArtifact);
    if (operation === 'plans') return Promise.resolve({ plans: [listedBrief] });
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${thread.id}`,
    JSON.stringify({
      tabs: [
        { id: 'plans', kind: 'plans' },
        { id: 'briefs', kind: 'briefs' },
        {
          id: `plan:${planArtifact.id}`,
          kind: 'plan',
          threadId: thread.id,
          artifactId: planArtifact.id,
        },
        {
          id: 'plan:brief-pending',
          kind: 'plan',
          threadId: thread.id,
          artifactId: 'brief-pending',
          artifactKind: 'brief',
        },
        {
          id: `plan:${briefArtifact.id}`,
          kind: 'plan',
          threadId: thread.id,
          artifactId: briefArtifact.id,
        },
        { id: `new-plan:${thread.id}`, kind: 'new-plan', threadId: thread.id },
      ],
      active: 'briefs',
      document: '',
    }),
  );

  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await render();
    const tab = (id: string) => document.getElementById(`tab-${id}`)!.parentElement!;

    expect(tab('plan:brief-pending').classList.contains('brief-tab')).toBe(true);
    expect(tab('plan:brief-pending').classList.contains('plan-tab')).toBe(false);
    expect(document.getElementById('tab-plan:brief-pending')!.textContent).toBe('Brief');

    expect(tab(`plan:${briefArtifact.id}`).classList.contains('brief-tab')).toBe(true);
    expect(tab(`plan:${briefArtifact.id}`).classList.contains('plan-tab')).toBe(false);

    expect(tab(`plan:${planArtifact.id}`).classList.contains('plan-tab')).toBe(true);
    expect(tab(`plan:${planArtifact.id}`).classList.contains('brief-tab')).toBe(false);
    expect(tab(`new-plan:${thread.id}`).classList.contains('plan-tab')).toBe(true);
    expect(tab(`new-plan:${thread.id}`).classList.contains('brief-tab')).toBe(false);
    for (const viewId of ['plans', 'briefs']) {
      expect(tab(viewId).classList.contains('view-tab')).toBe(true);
      expect(tab(viewId).classList.contains('plan-tab')).toBe(false);
      expect(tab(viewId).classList.contains('brief-tab')).toBe(false);
    }

    // Opening a brief in a new tab from the Briefs list styles that tab with --brief.
    const openNewTab = container.querySelector<HTMLButtonElement>(
      `button[aria-label="Open ${listedBrief.title} in new tab"]`,
    )!;
    await act(async () => openNewTab.click());
    expect(tab(`plan:${listedBrief.id}`).classList.contains('brief-tab')).toBe(true);
    expect(tab(`plan:${listedBrief.id}`).classList.contains('plan-tab')).toBe(false);
    expect(tab(`plan:${listedBrief.id}`).classList.contains('active')).toBe(true);
    expect(document.getElementById(`tab-plan:${listedBrief.id}`)!.textContent).toBe(
      listedBrief.title,
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: { document: 'brief:brief-created', threadId: thread.id },
        }),
      );
    });
    expect(tab('plan:brief-created').classList.contains('brief-tab')).toBe(true);
    expect(tab('plan:brief-created').classList.contains('plan-tab')).toBe(false);

    const seenBriefColors = new Set<string>();
    for (const theme of ['light', 'dark'] as const) {
      if (theme === 'dark') document.documentElement.dataset.theme = 'dark';
      else delete document.documentElement.dataset.theme;
      const rootStyle = getComputedStyle(document.documentElement);
      const briefColor = rootStyle.getPropertyValue('--brief').trim();
      const warningColor = rootStyle.getPropertyValue('--warning').trim();
      expect(briefColor).not.toBe('');
      expect(briefColor).not.toBe(warningColor);
      seenBriefColors.add(briefColor);
      expect(getComputedStyle(tab(`plan:${listedBrief.id}`)).color).toBe('var(--brief)');
      expect(getComputedStyle(tab('plan:brief-created')).color).toBe('var(--brief)');
      expect(getComputedStyle(tab('plan:brief-created')).boxShadow).toBe('none');
      expect(getComputedStyle(tab(`plan:${planArtifact.id}`)).color).toBe('var(--warning)');
    }
    expect(seenBriefColors.size).toBe(2);
  } finally {
    delete document.documentElement.dataset.theme;
    style.remove();
  }
});

it('opens Briefs via open_briefs (⌘K and Go → Briefs) and switches tabs 1–9 via go_to_tab', async () => {
  const fileListeners = new Set<(event: { payload: string }) => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    if (event === 'river-pilot-file-action') {
      const fn = handler as (event: { payload: string }) => void;
      fileListeners.add(fn);
      return () => fileListeners.delete(fn);
    }
    return () => {};
  });
  vi.mocked(workflow).mockImplementation((_threadId, operation) => {
    if (operation === 'plans') return Promise.resolve({ plans: [] });
    return new Promise(() => {});
  });
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');

  // Default config already binds Cmd+1..9 to go_to_tab (no keybindings override needed).
  const tabShortcuts: Config = defaultConfig;
  let visible = false;
  let chatShown = 0;
  let hiddenCount = 0;
  const reveal = vi.fn(() => {
    visible = true;
  });
  const hide = vi.fn(() => {
    visible = false;
    hiddenCount += 1;
  });
  const showChat = vi.fn(() => {
    visible = false;
    chatShown += 1;
  });

  const renderWith = async (takeover: boolean, cfg: Config = tabShortcuts) => {
    await act(async () =>
      root.render(
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={document.body as HTMLDivElement}
          config={cfg}
          warps={[]}
          threads={[thread]}
          visible={visible}
          takeover={takeover}
          showChat={showChat}
          reveal={reveal}
          hide={hide}
          thread={thread}
          openPalette={() => {}}
          fail={() => {}}
          select={() => {}}
          dates={{ from: '', to: '' }}
          setDates={() => {}}
        />,
      ),
    );
  };

  // Start in takeover mode (tabs at the top of the window above the chat) with Plans open.
  localStorage.setItem(
    `river-pilot-workspace-${thread.id}`,
    JSON.stringify({
      tabs: [{ id: 'plans', kind: 'plans' }],
      active: 'plans',
      document: '',
    }),
  );
  await renderWith(true);

  // ⌘K "Open Briefs" (`runAction('open_briefs')`) reveals the pane and opens Briefs.
  await act(async () => {
    expect(runAction('open_briefs')).toBe(true);
  });
  expect(reveal).toHaveBeenCalledTimes(1);
  await renderWith(true);
  expect(document.getElementById('tab-briefs')?.getAttribute('aria-selected')).toBe('true');

  // In takeover mode, tab 1 is the chat tab, tab 2 is Plans, tab 3 is Briefs.
  expect(container.querySelector('.chat-tab')?.getAttribute('title')).toBe('Owner (⌘1)');
  expect(document.getElementById('tab-plans')?.getAttribute('title')).toBe('Plans (⌘2)');
  expect(document.getElementById('tab-briefs')?.getAttribute('title')).toBe('Briefs (⌘3)');

  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '2',
        code: 'Digit2',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await renderWith(true);
  expect(document.getElementById('tab-plans')?.getAttribute('aria-selected')).toBe('true');

  // Pressing the active workspace tab's number again in takeover mode toggles back to Chat.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '2',
        code: 'Digit2',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(chatShown).toBe(1);
  await renderWith(true);
  expect(container.querySelector('.chat-tab')?.classList.contains('active')).toBe(true);

  // Re-open Plans via Cmd+2, then jump explicitly to Chat via Cmd+1.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '2',
        code: 'Digit2',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await renderWith(true);
  expect(document.getElementById('tab-plans')?.getAttribute('aria-selected')).toBe('true');

  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '1',
        code: 'Digit1',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(chatShown).toBe(2);
  await renderWith(true);
  expect(container.querySelector('.chat-tab')?.classList.contains('active')).toBe(true);

  // Go → Briefs (`river-pilot-file-action` with `open_briefs`) brings Briefs back to the front.
  await act(async () => {
    for (const fn of fileListeners) fn({ payload: 'open_briefs' });
  });
  expect(reveal).toHaveBeenCalledTimes(3);
  await renderWith(true);
  expect(document.getElementById('tab-briefs')?.getAttribute('aria-selected')).toBe('true');

  // In beside (sidebar) mode, there is no chat tab: tab 1 is Plans and tab 2 is Briefs.
  await renderWith(false);
  expect(document.getElementById('tab-plans')?.getAttribute('title')).toBe('Plans (⌘1)');
  expect(document.getElementById('tab-briefs')?.getAttribute('title')).toBe('Briefs (⌘2)');
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '1',
        code: 'Digit1',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(document.getElementById('tab-plans')?.getAttribute('aria-selected')).toBe('true');

  // Key repeat does not toggle/flicker the panel.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '1',
        code: 'Digit1',
        metaKey: true,
        repeat: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(hiddenCount).toBe(0);

  // Pressing the active tab's number again collapses the side panel; pressing again reopens it.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '1',
        code: 'Digit1',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(hiddenCount).toBe(1);
  await renderWith(false);
  expect(visible).toBe(false);

  // Out-of-range digit is a no-op and does not reopen the collapsed pane.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '5',
        code: 'Digit5',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  expect(visible).toBe(false);

  // Pressing Cmd+1 while collapsed reopens the pane on Plans.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: '1',
        code: 'Digit1',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await renderWith(false);
  expect(visible).toBe(true);
  expect(document.getElementById('tab-plans')?.getAttribute('aria-selected')).toBe('true');

  // A role="dialog" overlay (e.g. Settings or Command Palette) blocks Cmd+1..9 tab toggling.
  const modal = document.createElement('div');
  modal.setAttribute('role', 'dialog');
  document.body.append(modal);
  try {
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: '1',
          code: 'Digit1',
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(hiddenCount).toBe(1);
  } finally {
    modal.remove();
  }

  // Unbinding go_to_tab omits the shortcut hint from tab tooltips.
  await renderWith(false, {
    ...defaultConfig,
    keybindings: { chords: { go_to_tab: [] }, bindings: {}, errors: [] },
  });
  expect(document.getElementById('tab-plans')?.getAttribute('title')).toBe('Plans');
  await renderWith(false);

  // From a destination page (e.g. Pull Requests), opening Briefs or jumping to a tab
  // pushes a single history entry so one Back returns directly to the destination.
  const navigation = createNavigation({ thread: thread.id, destination: 'prs' }, localStorage);
  let navEntry = navigation.getState().current;
  const unsubscribe = navigation.subscribe(() => {
    navEntry = navigation.getState().current;
  });
  try {
    visible = false;
    const renderWithNav = async () => {
      await act(async () =>
        root.render(
          <NavigationContext.Provider value={{ history: navigation, entry: navEntry }}>
            <RecordPane
              save={vi.fn()}
              finish={vi.fn()}
              actionsTarget={document.body as HTMLDivElement}
              config={tabShortcuts}
              warps={[]}
              threads={[thread]}
              visible={visible}
              takeover={true}
              showChat={showChat}
              reveal={reveal}
              thread={thread}
              openPalette={() => {}}
              fail={() => {}}
              select={() => {}}
              dates={{ from: '', to: '' }}
              setDates={() => {}}
            />
          </NavigationContext.Provider>,
        ),
      );
    };
    await renderWithNav();
    await act(async () => {
      expect(runAction('open_briefs')).toBe(true);
    });
    expect(navigation.getState().current.location).toMatchObject({
      thread: thread.id,
      destination: undefined,
      document: { id: 'briefs', kind: 'briefs' },
    });
    expect(navigation.go('back')).toBe(true);
    expect(navigation.getState().current.location.destination).toBe('prs');

    // Same single-entry behavior for `go_to_tab` from a destination.
    await renderWithNav();
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: '2',
          code: 'Digit2',
          metaKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(navigation.getState().current.location).toMatchObject({
      thread: thread.id,
      destination: undefined,
      document: { id: 'plans', kind: 'plans' },
    });
    expect(navigation.go('back')).toBe(true);
    expect(navigation.getState().current.location.destination).toBe('prs');
  } finally {
    unsubscribe();
  }
});
