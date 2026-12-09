// @vitest-environment jsdom
import { act, useMemo, useSyncExternalStore } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { EditorView } from '@codemirror/view';
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RecordPane } from '../src/RecordPane';
import { preserveFileDraft, recoverFileDraft } from '../src/fileDrafts';
import { createNavigation, NavigationContext, type Navigation } from '../src/navigation';
import { defaultConfig, type Thread } from '../src/types';
import { runAction } from '../src/keys';
import { fileKey, type WorkspaceState, type WorkspaceTab } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: { path?: string }) => {
    if ((command === 'watch_document' || command === 'read_document') && args?.path) {
      return { path: args.path, content: `// disk ${args.path}\n`, hash: `hash:${args.path}` };
    }
    return {};
  }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(async () => {}) }));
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

async function renderPane(
  workspace: WorkspaceState,
  config = defaultConfig,
  closed?: WorkspaceTab[],
) {
  localStorage.setItem('river-pilot-workspace-owner', JSON.stringify(workspace));
  if (closed) {
    localStorage.setItem('river-pilot-workspace-closed-owner', JSON.stringify(closed));
  }
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={config}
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
  if (typeof globalThis.CSS === 'undefined' || typeof globalThis.CSS.escape !== 'function') {
    vi.stubGlobal('CSS', { escape: (value: string) => value.replace(/["\\]/g, '\\$&') });
  }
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

const tabEls = () => [...container.querySelectorAll<HTMLElement>('.editor-tab')];
const tabIds = () => tabEls().map((el) => el.dataset.tab);
const tabEl = (id: string) => tabEls().find((el) => el.dataset.tab === id)!;
const activeTabId = () =>
  container.querySelector<HTMLElement>('.editor-tab.active')?.dataset.tab ?? '';
const menuButton = (label: string) =>
  [...document.querySelectorAll<HTMLButtonElement>('.editor-tab-menu [role="menuitem"]')].find(
    (button) => button.textContent?.trim() === label,
  );

async function openTabMenu(id: string) {
  await act(async () => {
    tabEl(id).dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
  });
}

describe('RecordPane tab management', () => {
  it('closes other visible unpinned tabs, activates the clicked tab, and preserves pinned tabs, hidden views, and unsaved drafts', async () => {
    const fileA: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/alpha.ts')}`,
      kind: 'file',
      path: '/repo/src/alpha.ts',
      cwd: '/repo',
      host: null,
    };
    const fileB: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/beta.ts')}`,
      kind: 'file',
      path: '/repo/src/beta.ts',
      cwd: '/repo',
      host: null,
    };
    const draftKey = fileKey('/repo', '/repo/src/alpha.ts');
    preserveFileDraft(
      draftKey,
      {
        text: 'unsaved alpha edits',
        base: { path: '/repo/src/alpha.ts', content: 'disk alpha', hash: 'h1' },
        disk: { path: '/repo/src/alpha.ts', content: 'disk alpha', hash: 'h1' },
      },
      localStorage,
    );

    await renderPane(
      {
        tabs: [
          { id: 'instructions', kind: 'instructions', pinned: true },
          fileA,
          { id: 'daily', kind: 'daily' },
          fileB,
          { id: 'plans', kind: 'plans' },
        ],
        active: fileA.id,
        document: '',
      },
      { ...defaultConfig, daily: false },
    );

    // Daily is hidden while config.daily is false.
    expect(tabIds()).toEqual(['instructions', fileA.id, fileB.id, 'plans']);
    expect(activeTabId()).toBe(fileA.id);

    // Right-click inactive fileB and click Close other tabs.
    await openTabMenu(fileB.id);
    const closeOthers = menuButton('Close other tabs');
    expect(closeOthers).toBeTruthy();
    expect(closeOthers?.disabled).toBe(false);

    await act(async () => closeOthers!.click());

    // Pinned instructions + clicked fileB remain visible; fileB is now active.
    expect(tabIds()).toEqual(['instructions', fileB.id]);
    expect(activeTabId()).toBe(fileB.id);

    // Hidden daily tab is still preserved in saved workspace state.
    const saved = JSON.parse(
      localStorage.getItem('river-pilot-workspace-owner')!,
    ) as WorkspaceState;
    expect(saved.tabs.map((tab) => tab.id)).toEqual(['instructions', 'daily', fileB.id]);

    // Unsaved draft for closed fileA is kept intact in recovery storage.
    expect(recoverFileDraft(draftKey, localStorage)?.text).toBe('unsaved alpha edits');
    // Clear the in-memory draft map entry so later tests start clean.
    preserveFileDraft(
      draftKey,
      {
        text: 'disk alpha',
        base: { path: '/repo/src/alpha.ts', content: 'disk alpha', hash: 'h1' },
        disk: { path: '/repo/src/alpha.ts', content: 'disk alpha', hash: 'h1' },
      },
      localStorage,
    );

    // Now there are 0 other visible unpinned tabs: Close other tabs must be disabled.
    await openTabMenu(fileB.id);
    expect(menuButton('Close other tabs')?.disabled).toBe(true);
  });

  it('pins and unpins tabs, hides close affordance and blocks middle-click on pinned tabs, while allowing explicit Close tab', async () => {
    await renderPane({
      tabs: [
        { id: 'work', kind: 'work' },
        { id: 'plans', kind: 'plans' },
        { id: 'scratchpad', kind: 'scratchpad' },
      ],
      active: 'work',
      document: '',
    });

    // Pin scratchpad via context menu: moves to far left, becomes pinned, loses close button.
    await openTabMenu('scratchpad');
    expect(menuButton('Pin tab')).toBeTruthy();
    await act(async () => menuButton('Pin tab')!.click());

    expect(tabIds()).toEqual(['scratchpad', 'work', 'plans']);
    expect(tabEl('scratchpad').classList.contains('pinned')).toBe(true);
    expect(tabEl('scratchpad').querySelector('.close-tab')).toBeNull();
    expect(activeTabId()).toBe('work');

    // Middle-click on pinned tab does NOT close it.
    await act(async () => {
      tabEl('scratchpad').dispatchEvent(
        new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 }),
      );
    });
    expect(tabIds()).toEqual(['scratchpad', 'work', 'plans']);

    // Right-click menu now offers Unpin tab; clicking moves it to first unpinned slot.
    await openTabMenu('scratchpad');
    expect(menuButton('Unpin tab')).toBeTruthy();
    await act(async () => menuButton('Unpin tab')!.click());

    expect(tabIds()).toEqual(['scratchpad', 'work', 'plans']);
    expect(tabEl('scratchpad').classList.contains('pinned')).toBe(false);
    expect(tabEl('scratchpad').querySelector('.close-tab')).toBeTruthy();

    // Pin plans, then explicitly Close tab from its context menu (allowed like Chrome).
    await openTabMenu('plans');
    await act(async () => menuButton('Pin tab')!.click());
    expect(tabIds()).toEqual(['plans', 'scratchpad', 'work']);

    await openTabMenu('plans');
    await act(async () => menuButton('Close tab')!.click());
    expect(tabIds()).toEqual(['scratchpad', 'work']);
  });

  it('opens Search tabs via button and Mod+Shift+A, filters open and recently closed tabs, supports keyboard selection and inline close', async () => {
    const fileA: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/search/alpha.ts')}`,
      kind: 'file',
      path: '/repo/src/search/alpha.ts',
      cwd: '/repo',
      host: null,
    };
    const fileB: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/search/beta.ts')}`,
      kind: 'file',
      path: '/repo/src/search/beta.ts',
      cwd: '/repo',
      host: null,
    };
    const closedGamma: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/search/gamma.ts')}`,
      kind: 'file',
      path: '/repo/src/search/gamma.ts',
      cwd: '/repo',
      host: null,
    };

    await renderPane(
      {
        tabs: [{ id: 'instructions', kind: 'instructions', pinned: true }, fileA, fileB],
        active: fileA.id,
        document: '',
      },
      defaultConfig,
      [closedGamma],
    );

    // Open via .strip-tools button.
    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Search tabs"]');
    expect(trigger).toBeTruthy();
    await act(async () => trigger!.click());

    const popover = document.querySelector<HTMLElement>('.tab-search');
    expect(popover).toBeTruthy();
    const input = popover!.querySelector<HTMLInputElement>('input[placeholder="Search tabs…"]')!;
    expect(document.activeElement).toBe(input);

    // Pinned row shows pin badge and no inline close button; unpinned open rows have inline close button.
    const rows = [...popover!.querySelectorAll<HTMLElement>('[role="option"]')];
    expect(rows.map((row) => row.querySelector('.tab-search-title')?.textContent)).toEqual([
      'Instructions',
      'alpha.ts',
      'beta.ts',
      'gamma.ts',
    ]);
    expect(rows[0].querySelector('.tab-search-pin')).toBeTruthy();
    expect(rows[0].querySelector('.tab-search-close')).toBeNull();
    expect(rows[2].querySelector('.tab-search-close')).toBeTruthy();

    // Inline close on beta.ts closes the tab, moves it to Recently Closed, and keeps popover open!
    await act(async () => {
      rows[2].querySelector<HTMLButtonElement>('.tab-search-close')!.click();
    });
    expect(document.querySelector('.tab-search')).toBeTruthy();
    expect(tabIds()).toEqual(['instructions', fileA.id]);
    const closedRows = [
      ...document.querySelectorAll<HTMLElement>('.tab-search-row.closed .tab-search-title'),
    ].map((el) => el.textContent);
    expect(closedRows).toEqual(['beta.ts', 'gamma.ts']);

    // Filter for "gamma" (in Recently Closed) and press Enter to reopen it.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(input, 'gamma');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const filtered = [...document.querySelectorAll<HTMLElement>('.tab-search [role="option"]')];
    expect(filtered).toHaveLength(1);
    expect(filtered[0].querySelector('.tab-search-title')?.textContent).toBe('gamma.ts');

    await act(async () => {
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(document.querySelector('.tab-search')).toBeNull();
    expect(tabIds()).toEqual(['instructions', fileA.id, closedGamma.id]);
    expect(activeTabId()).toBe(closedGamma.id);

    // Open via Cmd+Shift+A keyboard shortcut, navigate with ArrowDown to alpha.ts, press Enter.
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'A',
          code: 'KeyA',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    const dialog = document.querySelector<HTMLElement>('.tab-search');
    expect(dialog).toBeTruthy();
    const searchInput = dialog!.querySelector<HTMLInputElement>('input')!;
    await act(async () => {
      searchInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    });
    await act(async () => {
      searchInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(document.querySelector('.tab-search')).toBeNull();
    expect(activeTabId()).toBe(fileA.id);

    // Toggle open and closed with Cmd+Shift+A, and dismiss with Escape.
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'a',
          code: 'KeyA',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(document.querySelector('.tab-search')).toBeTruthy();
    await act(async () => {
      document
        .querySelector<HTMLInputElement>('.tab-search input')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(document.querySelector('.tab-search')).toBeNull();

    // Command-palette dispatch works for both search_tabs and close_other_tabs.
    await act(async () => {
      runAction('search_tabs');
    });
    expect(document.querySelector('.tab-search')).toBeTruthy();
    await act(async () => {
      runAction('search_tabs');
    });
    expect(document.querySelector('.tab-search')).toBeNull();

    await act(async () => {
      runAction('close_other_tabs');
    });
    expect(tabIds()).toEqual(['instructions', fileA.id]);
    expect(activeTabId()).toBe(fileA.id);
  });

  it('keeps an unpinned tab unpinned when navigating Back through navigation history', async () => {
    const work: WorkspaceTab = { id: 'work', kind: 'work' };
    const plans: WorkspaceTab = { id: 'plans', kind: 'plans' };
    const scratchpad: WorkspaceTab = { id: 'scratchpad', kind: 'scratchpad' };
    localStorage.setItem(
      'river-pilot-workspace-owner',
      JSON.stringify({
        tabs: [work, plans, scratchpad],
        active: 'work',
        document: '',
      } satisfies WorkspaceState),
    );
    const history = createNavigation({ thread: thread.id, document: work }, localStorage);
    function Hosted({ nav }: { nav: Navigation }) {
      const { current: entry } = useSyncExternalStore(nav.subscribe, nav.getState);
      const navigation = useMemo(() => ({ history: nav, entry }), [nav, entry]);
      return (
        <NavigationContext value={navigation}>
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
          />
        </NavigationContext>
      );
    }
    await act(async () => root.render(<Hosted nav={history} />));

    // Pin work, visit plans, visit work (records a pinned snapshot in history), then visit plans.
    await openTabMenu('work');
    await act(async () => menuButton('Pin tab')!.click());
    expect(tabEl('work').classList.contains('pinned')).toBe(true);

    await act(async () => tabEl('plans').querySelector<HTMLButtonElement>('[role="tab"]')!.click());
    await act(async () => tabEl('work').querySelector<HTMLButtonElement>('[role="tab"]')!.click());
    await act(async () => tabEl('plans').querySelector<HTMLButtonElement>('[role="tab"]')!.click());

    // Unpin work while on plans, then navigate Back to the history entry that had pinned: true.
    await openTabMenu('work');
    await act(async () => menuButton('Unpin tab')!.click());
    expect(tabEl('work').classList.contains('pinned')).toBe(false);

    await act(async () => {
      history.go('back');
    });
    expect(activeTabId()).toBe('work');
    expect(tabEl('work').classList.contains('pinned')).toBe(false);
    const saved = JSON.parse(
      localStorage.getItem('river-pilot-workspace-owner')!,
    ) as WorkspaceState;
    expect(saved.tabs.find((tab) => tab.id === 'work')?.pinned).toBeUndefined();
  });

  it('keeps focus in Search tabs input when closing an active loaded FileEditor tab inline, and preserves live edits across Close other tabs and reopen', async () => {
    const fileA: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/live/alpha.ts')}`,
      kind: 'file',
      path: '/repo/src/live/alpha.ts',
      cwd: '/repo',
      host: null,
    };
    const fileB: WorkspaceTab = {
      id: `file:${fileKey('/repo', '/repo/src/live/beta.ts')}`,
      kind: 'file',
      path: '/repo/src/live/beta.ts',
      cwd: '/repo',
      host: null,
    };
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'watch_document' || command === 'read_document') {
        const path = (args as { path: string }).path;
        return { path, content: `// disk ${path}\n`, hash: `hash:${path}` };
      }
      return {};
    });

    await renderPane({
      tabs: [fileA, fileB],
      active: fileA.id,
      document: '',
    });

    // Wait for both lazy FileEditor instances to mount and finish watch_document.
    await vi.waitFor(() => {
      expect(container.querySelectorAll('.cm-content').length).toBe(2);
    });
    const panelFor = (id: string) =>
      [...container.querySelectorAll<HTMLElement>('.workspace-panel')].find(
        (panel) => panel.id === `panel-${id}`,
      )!;
    const viewA = EditorView.findFromDOM(
      panelFor(fileA.id).querySelector<HTMLElement>('.cm-editor')!,
    )!;
    expect(viewA).toBeTruthy();

    // Edit alpha.ts directly in its mounted CodeMirror editor.
    await act(async () => {
      viewA.dispatch({
        changes: { from: 0, to: viewA.state.doc.length, insert: 'export const liveEdit = 42;\n' },
      });
    });
    expect(tabEl(fileA.id).querySelector('.close-tab.dirty')).toBeTruthy();

    // Open Search tabs from alpha.ts's editor, select the same already-active tab, and press Enter:
    // focus returns to alpha.ts's CodeMirror editor instead of dropping to document.body.
    const cmContentA = panelFor(fileA.id).querySelector<HTMLElement>('.cm-content')!;
    cmContentA.focus();
    expect(document.activeElement).toBe(cmContentA);
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'a',
          code: 'KeyA',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    const reopenSameInput = document.querySelector<HTMLInputElement>('.tab-search input')!;
    expect(document.activeElement).toBe(reopenSameInput);
    await act(async () => {
      reopenSameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(document.querySelector('.tab-search')).toBeNull();
    expect(activeTabId()).toBe(fileA.id);
    expect(document.activeElement).toBe(cmContentA);

    // Open Search tabs while active alpha.ts is loaded, and close alpha.ts inline via ×.
    await act(async () =>
      container.querySelector<HTMLButtonElement>('button[aria-label="Search tabs"]')!.click(),
    );
    const searchInput = document.querySelector<HTMLInputElement>('.tab-search input')!;
    expect(document.activeElement).toBe(searchInput);

    const closeAlpha = document.querySelector<HTMLButtonElement>(
      '.tab-search button[aria-label="Close alpha.ts"]',
    )!;
    await act(async () => {
      closeAlpha.click();
    });
    await act(async () => {
      await Promise.resolve();
    });

    // Replacement loaded beta.ts became active, Search tabs stayed open, and focus stayed in Search tabs.
    expect(activeTabId()).toBe(fileB.id);
    expect(document.querySelector('.tab-search')).toBeTruthy();
    expect(document.activeElement).toBe(searchInput);

    // Reopen alpha.ts from Recently Closed inside Search tabs and verify the live edit survived.
    const reopenedRow = [...document.querySelectorAll<HTMLElement>('.tab-search-row.closed')].find(
      (row) => row.querySelector('.tab-search-title')?.textContent === 'alpha.ts',
    )!;
    expect(reopenedRow).toBeTruthy();
    await act(async () => {
      reopenedRow.click();
    });
    expect(document.querySelector('.tab-search')).toBeNull();
    expect(activeTabId()).toBe(fileA.id);

    await vi.waitFor(() => {
      const reopenedViewA = EditorView.findFromDOM(
        panelFor(fileA.id).querySelector<HTMLElement>('.cm-editor')!,
      );
      expect(reopenedViewA?.state.doc.toString()).toBe('export const liveEdit = 42;\n');
    });

    // Edit alpha.ts again, close it via Close other tabs from beta.ts, and reopen to verify pending edits survive.
    const reopenedViewA = EditorView.findFromDOM(
      panelFor(fileA.id).querySelector<HTMLElement>('.cm-editor')!,
    )!;
    await act(async () => {
      reopenedViewA.dispatch({
        changes: {
          from: 0,
          to: reopenedViewA.state.doc.length,
          insert: 'export const liveEdit = 99;\n',
        },
      });
    });
    await openTabMenu(fileB.id);
    await act(async () => menuButton('Close other tabs')!.click());
    expect(tabIds()).toEqual([fileB.id]);

    await act(async () =>
      container.querySelector<HTMLButtonElement>('button[aria-label="Search tabs"]')!.click(),
    );
    const closedAgain = [...document.querySelectorAll<HTMLElement>('.tab-search-row.closed')].find(
      (row) => row.querySelector('.tab-search-title')?.textContent === 'alpha.ts',
    )!;
    await act(async () => {
      closedAgain.click();
    });
    await vi.waitFor(() => {
      const finalViewA = EditorView.findFromDOM(
        panelFor(fileA.id).querySelector<HTMLElement>('.cm-editor')!,
      );
      expect(finalViewA?.state.doc.toString()).toBe('export const liveEdit = 99;\n');
    });
  });

  it('renders pinned tabs in a fixed rail outside the scrollable unpinned strip and tracks scrolled separator state', async () => {
    const scrollIntoView = vi.fn();
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value: scrollIntoView,
    });
    try {
      await renderPane({
        tabs: [
          { id: 'instructions', kind: 'instructions', pinned: true },
          { id: 'work', kind: 'work', pinned: true },
          { id: 'plans', kind: 'plans' },
          { id: 'briefs', kind: 'briefs' },
          { id: 'scratchpad', kind: 'scratchpad' },
        ],
        active: 'plans',
        document: '',
      });

      const header = container.querySelector<HTMLElement>('.workspace-header')!;
      const tabArea = header.querySelector<HTMLElement>('.workspace-tab-area')!;
      const tabstrip = tabArea.querySelector<HTMLElement>('.editor-tabstrip[role="tablist"]')!;
      const pinnedRail = tabstrip.querySelector<HTMLElement>('.editor-tabs-pinned')!;
      const divider = tabstrip.querySelector<HTMLElement>('.editor-tabs-divider')!;
      const unpinnedStrip = tabstrip.querySelector<HTMLElement>('.editor-tabs')!;
      const stripTools = header.querySelector<HTMLElement>('.strip-tools')!;

      expect(pinnedRail).toBeTruthy();
      expect(divider).toBeTruthy();
      expect(unpinnedStrip).toBeTruthy();
      // Pinned tabs live in their own non-scrolling rail outside .editor-tabs.
      expect(
        [...pinnedRail.querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
      ).toEqual(['instructions', 'work']);
      expect(
        [...unpinnedStrip.querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
      ).toEqual(['plans', 'briefs', 'scratchpad']);
      expect(unpinnedStrip.contains(tabEl('instructions'))).toBe(false);
      expect(unpinnedStrip.contains(tabEl('work'))).toBe(false);
      // .strip-tools stays docked as the trailing sibling in .workspace-header after .workspace-tab-area.
      expect(header.lastElementChild).toBe(stripTools);
      expect(tabArea.lastElementChild?.classList.contains('view-menu')).toBe(true);

      // Initially not scrolled.
      expect(tabstrip.dataset.scrolled).toBeUndefined();

      // Scrolling unpinned .editor-tabs to 400 keeps pinned rail fixed at 0 and marks the strip scrolled.
      await act(async () => {
        unpinnedStrip.scrollLeft = 400;
        unpinnedStrip.dispatchEvent(new Event('scroll'));
      });
      expect(unpinnedStrip.scrollLeft).toBe(400);
      expect(pinnedRail.scrollLeft).toBe(0);
      expect(tabstrip.dataset.scrolled).toBe('true');
      expect(pinnedRail.contains(tabEl('instructions'))).toBe(true);
      expect(pinnedRail.contains(tabEl('work'))).toBe(true);

      // Activating another unpinned tab scrolls it into view without displacing pinned tabs.
      scrollIntoView.mockClear();
      await act(async () => {
        tabEl('scratchpad').querySelector<HTMLButtonElement>('[role="tab"]')!.click();
      });
      expect(activeTabId()).toBe('scratchpad');
      expect(scrollIntoView).toHaveBeenCalledTimes(1);
      expect(scrollIntoView.mock.instances[0]).toBe(tabEl('scratchpad'));
      expect(pinnedRail.scrollLeft).toBe(0);

      // Scrolling back to 0 clears the scrolled separator state.
      await act(async () => {
        unpinnedStrip.scrollLeft = 0;
        unpinnedStrip.dispatchEvent(new Event('scroll'));
      });
      expect(tabstrip.dataset.scrolled).toBeUndefined();

      // Re-scroll, then close all unpinned tabs: divider disappears and scrolled state resets cleanly.
      await act(async () => {
        unpinnedStrip.scrollLeft = 400;
        unpinnedStrip.dispatchEvent(new Event('scroll'));
      });
      expect(tabstrip.dataset.scrolled).toBe('true');

      for (const id of ['plans', 'briefs', 'scratchpad']) {
        await openTabMenu(id);
        await act(async () => menuButton('Close tab')!.click());
      }
      expect(tabIds()).toEqual(['instructions', 'work']);
      expect(tabstrip.querySelector('.editor-tabs-divider')).toBeNull();
      expect(unpinnedStrip.scrollLeft).toBe(0);
      expect(tabstrip.dataset.scrolled).toBeUndefined();
    } finally {
      delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    }
  });

  it('traverses pinned and unpinned tabs seamlessly in order with ArrowLeft, ArrowRight, Home, and End', async () => {
    await renderPane({
      tabs: [
        { id: 'instructions', kind: 'instructions', pinned: true },
        { id: 'work', kind: 'work', pinned: true },
        { id: 'plans', kind: 'plans' },
        { id: 'briefs', kind: 'briefs' },
      ],
      active: 'instructions',
      document: '',
    });

    const tabstrip = container.querySelector<HTMLElement>('.editor-tabstrip[role="tablist"]')!;
    const tabButton = (id: string) => tabEl(id).querySelector<HTMLButtonElement>('[role="tab"]')!;
    const press = async (key: string) => {
      await act(async () => {
        tabstrip.dispatchEvent(
          new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }),
        );
      });
    };

    tabButton('instructions').focus();
    expect(activeTabId()).toBe('instructions');

    // ArrowRight moves across pinned tabs and into the scrollable unpinned strip.
    await press('ArrowRight');
    expect(activeTabId()).toBe('work');
    expect(document.activeElement).toBe(tabButton('work'));

    await press('ArrowRight');
    expect(activeTabId()).toBe('plans');
    expect(document.activeElement).toBe(tabButton('plans'));

    // End jumps to the last unpinned tab, and ArrowRight wraps back to the first pinned tab.
    await press('End');
    expect(activeTabId()).toBe('briefs');
    expect(document.activeElement).toBe(tabButton('briefs'));

    await press('ArrowRight');
    expect(activeTabId()).toBe('instructions');
    expect(document.activeElement).toBe(tabButton('instructions'));

    // ArrowLeft wraps back to the last unpinned tab, then walks left across the boundary into pinned.
    await press('ArrowLeft');
    expect(activeTabId()).toBe('briefs');
    expect(document.activeElement).toBe(tabButton('briefs'));

    await press('ArrowLeft');
    expect(activeTabId()).toBe('plans');
    await press('ArrowLeft');
    expect(activeTabId()).toBe('work');
    expect(document.activeElement).toBe(tabButton('work'));

    // Home jumps to the first pinned tab.
    await press('Home');
    expect(activeTabId()).toBe('instructions');
    expect(document.activeElement).toBe(tabButton('instructions'));
  });

  it('moves tabs cleanly between pinned and unpinned rails and supports pointer reordering in each rail', async () => {
    await renderPane(
      {
        tabs: [
          { id: 'instructions', kind: 'instructions', pinned: true },
          { id: 'work', kind: 'work', pinned: true },
          { id: 'plans', kind: 'plans' },
          { id: 'briefs', kind: 'briefs' },
        ],
        active: 'plans',
        document: '',
      },
      {
        ...defaultConfig,
        keybindings: {
          chords: { select_thread: [], go_to_tab: ['cmd+{n}'] },
          bindings: { select_thread: [], go_to_tab: ['mod+{n}'] },
          errors: [],
        },
      },
    );

    const tabstrip = container.querySelector<HTMLElement>('.editor-tabstrip[role="tablist"]')!;
    const pinnedRail = () => tabstrip.querySelector<HTMLElement>('.editor-tabs-pinned');
    const unpinnedStrip = () => tabstrip.querySelector<HTMLElement>('.editor-tabs')!;

    // Helper to assign horizontal rects inside a rail (optionally constrained narrower than a tab).
    const mockRailRects = (
      rail: HTMLElement,
      {
        tabWidth = 100,
        railWidth,
        railLeft = 0,
      }: { tabWidth?: number; railWidth?: number; railLeft?: number } = {},
    ) => {
      const items = [...rail.querySelectorAll<HTMLElement>('.editor-tab')];
      const contentWidth = items.length * tabWidth;
      Object.defineProperty(rail, 'scrollWidth', {
        configurable: true,
        get: () => contentWidth,
      });
      Object.defineProperty(rail, 'clientWidth', {
        configurable: true,
        get: () => railWidth ?? contentWidth,
      });
      vi.spyOn(rail, 'getBoundingClientRect').mockImplementation(
        () => new DOMRect(railLeft, 0, railWidth ?? contentWidth, 28),
      );
      items.forEach((item) => {
        vi.spyOn(item, 'getBoundingClientRect').mockImplementation(() => {
          const currentIndex = [...rail.querySelectorAll<HTMLElement>('.editor-tab')].indexOf(item);
          const match = /translateX\((-?\d+(?:\.\d+)?)px\)/.exec(item.style.transform);
          const dx = match ? Number(match[1]) : 0;
          const left = railLeft + currentIndex * tabWidth - rail.scrollLeft + dx;
          return new DOMRect(left, 0, tabWidth, 28);
        });
      });
    };

    // Drag first pinned tab right past the second pinned tab inside .editor-tabs-pinned.
    mockRailRects(pinnedRail()!);
    await act(async () => {
      tabEl('instructions').dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 20 }),
      );
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 90 }));
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 90 }));
    });
    expect(
      [...pinnedRail()!.querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['work', 'instructions']);
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['plans', 'briefs']);

    // Drag first unpinned tab right past the second even when the unpinned rail is narrower than one tab (80px < 160px).
    mockRailRects(unpinnedStrip(), { tabWidth: 160, railWidth: 80, railLeft: 200 });
    await act(async () => {
      tabEl('plans').dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 220 }),
      );
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 310 }));
      // Held tab scrolls the overflowing rail to follow the pointer instead of disappearing off-rail.
      const heldBox = tabEl('plans').getBoundingClientRect();
      expect(unpinnedStrip().scrollLeft).toBeGreaterThan(0);
      expect(heldBox.left).toBeLessThanOrEqual(200);
      expect(heldBox.right).toBeGreaterThanOrEqual(280);
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 310 }));
    });
    expect(
      [...pinnedRail()!.querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['work', 'instructions']);
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['briefs', 'plans']);

    // Drag the second unpinned tab left past the first while the constrained rail is scrolled (scrollLeft = 160).
    unpinnedStrip().scrollLeft = 160;
    await act(async () => {
      tabEl('plans').dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 220 }),
      );
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 130 }));
      expect(unpinnedStrip().scrollLeft).toBeLessThan(160);
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 130 }));
    });
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['plans', 'briefs']);
    unpinnedStrip().scrollLeft = 0;

    // On a normal overflowing rail (240px viewport, 100px tabs), dragging past the right edge
    // auto-scrolls the rail while clamping the held tab inside the visible rail box.
    mockRailRects(unpinnedStrip(), { tabWidth: 100, railWidth: 150, railLeft: 200 });
    await act(async () => {
      tabEl('plans').dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 220 }),
      );
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 360 }));
      const heldBox = tabEl('plans').getBoundingClientRect();
      expect(unpinnedStrip().scrollLeft).toBe(50);
      expect(heldBox.left).toBeGreaterThanOrEqual(200);
      expect(heldBox.right).toBeLessThanOrEqual(350);
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 360 }));
    });
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['briefs', 'plans']);
    // Reorder back to plans, briefs before Mod+1..4 checks.
    unpinnedStrip().scrollLeft = 50;
    await act(async () => {
      tabEl('plans').dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 270 }),
      );
      window.dispatchEvent(new MouseEvent('pointermove', { bubbles: true, clientX: 190 }));
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 190 }));
    });
    unpinnedStrip().scrollLeft = 0;

    // Mod+1..4 selects pinned tabs first, then unpinned tabs in visual order.
    for (const [digit, expected] of [
      ['1', 'work'],
      ['2', 'instructions'],
      ['3', 'plans'],
      ['4', 'briefs'],
    ] as const) {
      await act(async () => {
        window.dispatchEvent(
          new KeyboardEvent('keydown', {
            key: digit,
            code: `Digit${digit}`,
            metaKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
      });
      expect(activeTabId()).toBe(expected);
    }

    // Pin briefs: moves from .editor-tabs into .editor-tabs-pinned at the end of pinned tabs.
    await openTabMenu('briefs');
    await act(async () => menuButton('Pin tab')!.click());
    expect(
      [...pinnedRail()!.querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['work', 'instructions', 'briefs']);
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['plans']);

    // Unpin all three pinned tabs: moves them back into .editor-tabs and removes pinned rail & divider.
    for (const id of ['work', 'instructions', 'briefs']) {
      await openTabMenu(id);
      await act(async () => menuButton('Unpin tab')!.click());
    }
    expect(pinnedRail()).toBeNull();
    expect(tabstrip.querySelector('.editor-tabs-divider')).toBeNull();
    expect(
      [...unpinnedStrip().querySelectorAll<HTMLElement>('.editor-tab')].map((el) => el.dataset.tab),
    ).toEqual(['briefs', 'instructions', 'work', 'plans']);
    expect(container.querySelector('.workspace-header')?.lastElementChild?.className).toBe(
      'strip-tools',
    );
  });

  it('tracks pinned-rail overflow affordances and reveals the active pinned tab on rail resize', async () => {
    const observers: { callback: ResizeObserverCallback; targets: Set<Element> }[] = [];
    vi.stubGlobal(
      'ResizeObserver',
      class {
        #entry: { callback: ResizeObserverCallback; targets: Set<Element> };
        constructor(callback: ResizeObserverCallback) {
          this.#entry = { callback, targets: new Set() };
          observers.push(this.#entry);
        }
        observe(target: Element) {
          this.#entry.targets.add(target);
        }
        disconnect() {
          this.#entry.targets.clear();
        }
      },
    );
    const scrollIntoView = vi.fn();
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value: scrollIntoView,
    });
    try {
      await renderPane({
        tabs: [
          { id: 'instructions', kind: 'instructions', pinned: true },
          { id: 'work', kind: 'work', pinned: true },
          { id: 'plans', kind: 'plans', pinned: true },
          { id: 'briefs', kind: 'briefs' },
        ],
        active: 'plans',
        document: '',
      });

      const tabstrip = container.querySelector<HTMLElement>('.editor-tabstrip[role="tablist"]')!;
      const pinnedRail = tabstrip.querySelector<HTMLElement>('.editor-tabs-pinned')!;
      let pinnedClientWidth = 300;
      const pinnedScrollWidth = 300;
      Object.defineProperty(pinnedRail, 'clientWidth', {
        configurable: true,
        get: () => pinnedClientWidth,
      });
      Object.defineProperty(pinnedRail, 'scrollWidth', {
        configurable: true,
        get: () => pinnedScrollWidth,
      });

      const railObserver = observers.find((entry) => entry.targets.has(pinnedRail))!;
      expect(railObserver).toBeTruthy();
      const resizeEntry = (target: Element, width: number): ResizeObserverEntry => ({
        target,
        contentRect: new DOMRect(0, 0, width, 28),
        borderBoxSize: [],
        contentBoxSize: [],
        devicePixelContentBoxSize: [],
      });

      // Seed initial width (300px, fits all pinned tabs), then narrow to 120px.
      scrollIntoView.mockClear();
      await act(async () => {
        railObserver.callback([resizeEntry(pinnedRail, 300)], {} as ResizeObserver);
      });
      expect(tabstrip.dataset.pinnedOverflow).toBeUndefined();
      expect(tabstrip.dataset.pinnedScrolled).toBeUndefined();

      scrollIntoView.mockClear();
      pinnedClientWidth = 120;
      await act(async () => {
        railObserver.callback([resizeEntry(pinnedRail, 120)], {} as ResizeObserver);
      });
      // Narrowing the pinned rail reveals the active pinned tab and sets data-pinned-overflow.
      expect(scrollIntoView).toHaveBeenCalledTimes(1);
      expect(scrollIntoView.mock.instances[0]).toBe(tabEl('plans'));
      expect(tabstrip.dataset.pinnedOverflow).toBe('true');
      expect(tabstrip.dataset.pinnedScrolled).toBeUndefined();

      // Scrolling midway sets both left and right pinned affordance attributes.
      await act(async () => {
        pinnedRail.scrollLeft = 80;
        pinnedRail.dispatchEvent(new Event('scroll'));
      });
      expect(tabstrip.dataset.pinnedScrolled).toBe('true');
      expect(tabstrip.dataset.pinnedOverflow).toBe('true');

      // Scrolling to the end clears right-edge overflow while keeping left-edge scrolled state.
      await act(async () => {
        pinnedRail.scrollLeft = 180;
        pinnedRail.dispatchEvent(new Event('scroll'));
      });
      expect(tabstrip.dataset.pinnedScrolled).toBe('true');
      expect(tabstrip.dataset.pinnedOverflow).toBeUndefined();

      // Widening back so all pinned tabs fit clears both pinned overflow indicators.
      pinnedClientWidth = 320;
      pinnedRail.scrollLeft = 0;
      await act(async () => {
        railObserver.callback([resizeEntry(pinnedRail, 320)], {} as ResizeObserver);
      });
      expect(tabstrip.dataset.pinnedScrolled).toBeUndefined();
      expect(tabstrip.dataset.pinnedOverflow).toBeUndefined();
    } finally {
      delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
    }
  });

  it('exposes Search tabs, Find in pane, and Quick Open from the narrow-pane overflow menu and closes it when widened', async () => {
    const observers: { callback: ResizeObserverCallback; targets: Set<Element> }[] = [];
    vi.stubGlobal(
      'ResizeObserver',
      class {
        #entry: { callback: ResizeObserverCallback; targets: Set<Element> };
        constructor(callback: ResizeObserverCallback) {
          this.#entry = { callback, targets: new Set() };
          observers.push(this.#entry);
        }
        observe(target: Element) {
          this.#entry.targets.add(target);
        }
        disconnect() {
          this.#entry.targets.clear();
        }
      },
    );
    await renderPane({
      tabs: [{ id: 'work', kind: 'work' }],
      active: 'work',
      document: '',
    });

    const overflow = container.querySelector<HTMLButtonElement>(
      '.strip-tools button[aria-label="More workspace tools"]',
    )!;
    expect(overflow).toBeTruthy();

    // Open the overflow menu and inspect its items.
    await act(async () => overflow.click());
    const menu = () =>
      document.querySelector<HTMLElement>('[role="menu"][aria-label="Workspace tools"]');
    expect(menu()).toBeTruthy();
    const item = (label: string) =>
      [...menu()!.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((button) =>
        button.textContent?.startsWith(label),
      );
    expect(item('Search tabs')).toBeTruthy();
    expect(item('Find in pane')).toBeTruthy();
    expect(item('Quick Open')).toBeTruthy();

    // Choosing Search tabs opens the TabSearch popover.
    await act(async () => item('Search tabs')!.click());
    expect(menu()).toBeNull();
    expect(document.querySelector('.tab-search')).toBeTruthy();

    // Clicking the overflow trigger while TabSearch is open closes TabSearch and opens the menu.
    await act(async () => overflow.click());
    expect(document.querySelector('.tab-search')).toBeNull();
    expect(menu()).toBeTruthy();

    // Choosing Find in pane opens pane find.
    await act(async () => item('Find in pane')!.click());
    expect(menu()).toBeNull();
    expect(container.querySelector('.chat-find')).toBeTruthy();

    // Choosing Quick Open opens the file picker dialog.
    await act(async () => overflow.click());
    await act(async () => item('Quick Open')!.click());
    expect(menu()).toBeNull();
    expect(document.querySelector('.file-picker')).toBeTruthy();

    // Widening the header so the overflow trigger collapses to 0×0 closes an open overflow menu.
    await act(async () => overflow.click());
    expect(menu()).toBeTruthy();
    const header = container.querySelector<HTMLElement>('.workspace-header')!;
    header.getBoundingClientRect = () => new DOMRect(0, 0, 420, 41);
    overflow.getBoundingClientRect = () => new DOMRect(0, 0, 0, 0);
    const headerObserver = observers.find((entry) => entry.targets.has(header))!;
    expect(headerObserver).toBeTruthy();
    await act(async () => {
      headerObserver.callback(
        [
          {
            target: header,
            contentRect: new DOMRect(0, 0, 420, 41),
            borderBoxSize: [],
            contentBoxSize: [],
            devicePixelContentBoxSize: [],
          },
        ],
        {} as ResizeObserver,
      );
    });
    expect(menu()).toBeNull();
  });
});
