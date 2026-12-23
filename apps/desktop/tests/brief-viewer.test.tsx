// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { asciiJson } from '../src/attachments';
import { findWarpCaptain } from '../src/BriefBar';
import { briefFileName } from '../src/briefDownload';
import { resetBriefStateForTest } from '../src/briefState';
import { parseMarkdownTree } from '../src/markdownTree';
import { createNavigation, NavigationContext } from '../src/navigation';
import { patchBriefSummary, resetPlanStoreForTest } from '../src/planStore';
import { rowsStore } from '../src/rows';
import { useInsertRequests } from '../src/QuoteSelection';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Artifact, type Thread, type Warp } from '../src/types';
import { emptyWorkspace, openTab } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: () => undefined,
  parseDocumentMarkdown: vi.fn(async (text: string, active: () => boolean) => {
    if (!active()) return;
    return parseMarkdownTree(text);
  }),
}));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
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
vi.mock('../src/api', () => ({
  workflow: vi.fn(() => new Promise(() => {})),
  act: vi.fn(() => new Promise(() => {})),
  isLinkError: () => false,
}));

const warp: Warp = { id: 'w1', name: 'Devbox Infrastructure', color: 2 } as Warp;
const chief: Thread = {
  id: 'chief',
  title: 'Chief of Staff',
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
  warp: 'w1',
};
const worker: Thread = {
  ...chief,
  id: 'worker',
  title: 'Kernel Bench',
  position: 1,
  reportsTo: 'chief',
};

const brief1: Artifact = {
  id: 'brief-1',
  threadId: 'worker',
  kind: 'brief',
  title: 'Morning brief',
  summary: 'Latest numbers',
  text: '# Morning\n\n| Col | Val |\n| --- | --- |\n| A | 1 |',
  revision: 2,
  at: '2026-12-04T18:05:00Z',
  unread: true,
  archived: false,
};
const brief2: Artifact = {
  id: 'brief-2',
  threadId: 'chief',
  kind: 'brief',
  title: 'Earlier brief',
  summary: 'Prior hour',
  text: '# Earlier',
  revision: 1,
  at: '2026-12-04T17:05:00Z',
  unread: false,
  archived: false,
};
const brief3: Artifact = {
  id: 'brief-3',
  threadId: 'chief',
  kind: 'brief',
  title: 'Oldest active brief',
  summary: 'Baseline',
  text: '# Oldest',
  revision: 1,
  at: '2026-12-04T16:05:00Z',
  unread: true,
  archived: false,
};

let container: HTMLDivElement;
let root: Root;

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
  vi.mocked(workflow).mockClear();
  resetBriefStateForTest();
  resetPlanStoreForTest();
  patchBriefSummary(brief1.id, { unread: true, archived: false });
  patchBriefSummary(brief2.id, { unread: false, archived: false });
  patchBriefSummary(brief3.id, { unread: true, archived: false });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

function mockBriefWorkflow() {
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plan' && id === brief1.id) return Promise.resolve({ ...brief1 });
    if (operation === 'plan' && id === brief2.id) return Promise.resolve({ ...brief2 });
    if (operation === 'plan' && id === brief3.id) return Promise.resolve({ ...brief3 });
    if (operation === 'plans') {
      return Promise.resolve({
        plans: [brief1, brief2, brief3].map((b) => ({
          id: b.id,
          threadId: b.threadId,
          kind: 'brief' as const,
          title: b.title,
          summary: b.summary,
          revision: b.revision,
          at: b.at,
          unread: b.unread,
          archived: b.archived,
        })),
      });
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });
}

it('opens briefs in-place inside the Briefs tab (Gmail-style), supports icon actions, thread link without closing, move to new tab, and keyboard cycling', async () => {
  const inserted: string[] = [];
  function InsertSpy() {
    useInsertRequests(chief.id, (text) => inserted.push(text));
    return null;
  }
  mockBriefWorkflow();

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs' }],
      active: 'briefs',
      document: '',
    }),
  );

  const history = createNavigation(
    { thread: chief.id, document: { id: 'briefs', kind: 'briefs' } },
    localStorage,
  );
  const openThreadKeepingBrief = vi.fn();
  const revealChat = vi.fn();

  await act(async () =>
    root.render(
      <NavigationContext.Provider value={{ history, entry: history.getState().current }}>
        <InsertSpy />
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={document.body as HTMLDivElement}
          config={defaultConfig}
          warps={[warp]}
          threads={[chief, worker]}
          reveal={() => {}}
          takeover
          showChat={revealChat}
          revealChat={revealChat}
          thread={chief}
          openPalette={() => {}}
          fail={() => {}}
          select={() => {}}
          openThreadKeepingBrief={openThreadKeepingBrief}
          dates={{ from: '', to: '' }}
          setDates={() => {}}
        />
      </NavigationContext.Provider>,
    ),
  );

  // Clicking a brief row opens it IN-PLACE inside the Briefs tab (no new tab created)
  // AND immediately exposes Preview / Edit / Live with explicit data-view-actions="shown".
  expect(
    container.querySelector('.workspace-document-actions')?.getAttribute('data-view-actions'),
  ).toBeNull();
  const firstRow = container.querySelector<HTMLElement>('.file-list-entry')!;
  await act(async () => firstRow.click());
  expect(container.querySelectorAll('.editor-tab')).toHaveLength(1);
  expect(container.querySelectorAll('.editor-tab.brief-tab')).toHaveLength(0);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(history.getState().current.title).toBe('Morning brief');
  // The view toggle sits in the brief's own bar, left of its icons; no row of its own shows.
  expect(
    container.querySelector('.workspace-document-actions')?.getAttribute('data-view-actions'),
  ).toBeNull();
  expect(container.querySelector('.document-view-actions')?.childElementCount).toBe(0);
  const briefActions = container.querySelector('.brief-bar .brief-bar-actions')!;
  expect(briefActions.firstElementChild?.className).toBe('brief-bar-view');
  expect(
    [...briefActions.querySelectorAll('.brief-bar-view button')].map((b) => b.textContent),
  ).toEqual(['Editor']);
  expect(briefActions.querySelector('[aria-label="Find in brief"]')).toBeNull();
  expect(
    briefActions.querySelector('.brief-bar-view + [aria-label="Link to chat"]'),
  ).not.toBeNull();

  // Opening an unread brief automatically marks it read.
  expect(workflow).toHaveBeenCalledWith('worker', 'set_brief_state', {
    id: brief1.id,
    unread: false,
  });

  // BriefBar uses icons (no Mark unread, no r2/r3 revision badge) + Back to briefs + Move to new tab.
  const bar = container.querySelector('.brief-bar')!;
  expect(bar.querySelector('.warp-tag')?.textContent).toBe('Devbox Infrastructure');
  expect(bar.querySelector('.brief-bar-position')?.textContent).toBe('1 / 3');
  expect(bar.textContent).not.toContain('r2');
  expect(bar.textContent).not.toContain('Mark unread');
  expect(bar.querySelector('button[aria-label="Back to briefs"]')).not.toBeNull();
  expect(bar.querySelector('button[aria-label="Link to chat"]')).not.toBeNull();
  expect(bar.querySelector('button[aria-label="Archive"]')).not.toBeNull();
  expect(bar.querySelector('button[aria-label="Move to new tab"]')).not.toBeNull();

  // Clicking generating thread passes the open in-place brief tab so switching chat keeps the brief open.
  act(() => bar.querySelector<HTMLButtonElement>('.brief-bar-owner')!.click());
  expect(openThreadKeepingBrief).toHaveBeenCalledWith(
    'worker',
    expect.objectContaining({
      id: 'briefs',
      kind: 'briefs',
      briefId: brief1.id,
      briefThreadId: brief1.threadId,
    }),
  );

  // Clicking Link to chat inserts `[Title](brief:<id>)` and reveals chat.
  act(() => bar.querySelector<HTMLButtonElement>('button[aria-label="Link to chat"]')!.click());
  expect(revealChat).toHaveBeenCalledTimes(1);
  expect(inserted).toEqual([`[Morning brief](brief:${brief1.id})`]);

  // Stepping Next stays inside the Briefs tab (no new tab created, replaces history entry).
  const backCountBefore = history.getState().back.length;
  await act(async () =>
    bar.querySelector<HTMLButtonElement>('button[aria-label="Next brief"]')!.click(),
  );
  expect(container.querySelectorAll('.editor-tab')).toHaveLength(1);
  expect(container.querySelector('.brief-bar-position')?.textContent).toBe('2 / 3');
  expect(history.getState().back.length).toBe(backCountBefore);

  // Keyboard `[` is ignored when a modal dialog is open or focus is outside the pane.
  const dialog = document.createElement('dialog');
  dialog.setAttribute('open', '');
  document.body.append(dialog);
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '[', bubbles: true }));
  });
  expect(container.querySelector('.brief-bar-position')?.textContent).toBe('2 / 3');
  dialog.remove();

  const outsideButton = document.createElement('button');
  document.body.append(outsideButton);
  outsideButton.focus();
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '[', bubbles: true }));
  });
  expect(container.querySelector('.brief-bar-position')?.textContent).toBe('2 / 3');
  outsideButton.remove();

  // Keyboard `[` works (including Alt-composed `[` on European layouts) when pane is active.
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: '[', altKey: true, bubbles: true }));
  });
  expect(container.querySelector('.brief-bar-position')?.textContent).toBe('1 / 3');

  // Clicking Back to briefs returns straight to the Briefs list and keeps the tab titled "Briefs".
  act(() =>
    container
      .querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Back to briefs"]')!
      .click(),
  );
  expect(container.querySelector('.brief-list:not([hidden])')).not.toBeNull();
  expect(container.querySelector('.brief-bar')).toBeNull();
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');

  // Re-open in-place and click Move to new tab -> opens standalone tab, keeps Briefs tab titled "Briefs",
  // and replaces the in-place history entry so Back returns to the list rather than reopening in-place.
  await act(async () => container.querySelector<HTMLElement>('.file-list-entry')!.click());
  const backLenBeforeMove = history.getState().back.length;
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Move to new tab"]')!
      .click(),
  );
  expect(document.getElementById(`tab-plan:${brief1.id}`)).not.toBeNull();
  expect(document.getElementById(`tab-plan:${brief1.id}`)?.textContent).toBe('Morning brief');
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(history.getState().back.length).toBe(backLenBeforeMove);
  // Standalone brief tab hides Back to briefs, Move to new tab, and Previous/Next cycling,
  // exposes a "Go to Briefs" button, and makes the Warp badge clickable to open the Warp captain.
  const standaloneBar = container.querySelector('.workspace-panel:not([hidden]) .brief-bar')!;
  expect(standaloneBar.querySelector('button[aria-label="Back to briefs"]')).toBeNull();
  expect(standaloneBar.querySelector('button[aria-label="Move to new tab"]')).toBeNull();
  expect(standaloneBar.querySelector('button[aria-label="Previous brief"]')).toBeNull();
  expect(standaloneBar.querySelector('button[aria-label="Next brief"]')).toBeNull();
  expect(standaloneBar.querySelector('.brief-bar-position')).toBeNull();
  expect(standaloneBar.querySelector('button[aria-label="Go to Briefs"]')).not.toBeNull();

  // Keyboard `[` / `]` does NOT cycle a standalone specific brief tab.
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: ']', bubbles: true }));
  });
  expect(document.getElementById(`tab-plan:${brief1.id}`)?.getAttribute('aria-selected')).toBe(
    'true',
  );

  // Clicking the Warp badge navigates to the warp's captain (Chief of Staff) while keeping the brief open.
  openThreadKeepingBrief.mockClear();
  act(() => standaloneBar.querySelector<HTMLButtonElement>('button.brief-bar-warp')!.click());
  expect(openThreadKeepingBrief).toHaveBeenCalledWith(
    'chief',
    expect.objectContaining({ id: `plan:${brief1.id}`, kind: 'plan', artifactId: brief1.id }),
  );

  // Clicking "Go to Briefs" switches cleanly to the main Briefs tab.
  act(() =>
    standaloneBar.querySelector<HTMLButtonElement>('button[aria-label="Go to Briefs"]')!.click(),
  );
  expect(document.getElementById('tab-briefs')?.getAttribute('aria-selected')).toBe('true');
  expect(container.querySelector('.brief-list:not([hidden])')).not.toBeNull();
});

it('resolves warp captain from structured thread graph (multi-hop chain, ignores retired/reviewers, no false positives)', () => {
  const captain: Thread = {
    ...chief,
    id: 'cap',
    title: 'Alpha Lead',
    position: 2,
    persistent: { tickSecs: 3600 },
  };
  const midLead: Thread = { ...chief, id: 'mid', title: 'Mid Lead', position: 0, parent: 'cap' };
  const subWorker: Thread = {
    ...chief,
    id: 'sub',
    title: 'Sub Worker',
    position: 1,
    reportsTo: 'mid',
  };
  const reviewer1: Thread = {
    ...chief,
    id: 'rev1',
    title: 'Rev 1',
    parent: 'mid',
    placement: 'retired',
    role: { kind: 'reviewer', author: 'mid' },
  };
  const reviewer2: Thread = {
    ...chief,
    id: 'rev2',
    title: 'Rev 2',
    parent: 'mid',
    placement: 'retired',
    role: { kind: 'reviewer', author: 'mid' },
  };
  const bystander: Thread = { ...chief, id: 'bys', title: 'Bystander', position: 1 };
  const bystander2: Thread = { ...chief, id: 'bys2', title: 'Bystander 2', position: 0 };
  const deletedLead: Thread = { ...chief, id: 'del', title: 'Deleted', position: 0, deleted: true };

  // Multi-hop chain (sub -> mid -> cap) climbs to the in-warp root captain even when mid has more children/reviewers.
  expect(
    findWarpCaptain('w1', subWorker, [
      midLead,
      captain,
      subWorker,
      reviewer1,
      reviewer2,
      deletedLead,
    ])?.id,
  ).toBe('cap');
  // From captain's own brief, in-warp root beats subordinate midLead despite midLead's reviewer children.
  expect(
    findWarpCaptain('w1', captain, [midLead, captain, subWorker, reviewer1, reviewer2, deletedLead])
      ?.id,
  ).toBe('cap');
  // Without reportsTo/children, persistent/delegate thread beats non-standing lower-position thread.
  expect(findWarpCaptain('w1', bystander, [bystander, captain, deletedLead])?.id).toBe('cap');
  // Unrelated sibling threads with no structural leadership signal return undefined (no mislabeled captain).
  expect(findWarpCaptain('w1', bystander, [bystander, bystander2])).toBeUndefined();
});

it('preserves originating filtered Briefs list state on Back and advances or returns to list on Archive', async () => {
  mockBriefWorkflow();
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs' }],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  // Filter Briefs list to Unread only (brief1 and brief3, excluding read brief2).
  const unreadFilter = [
    ...container.querySelectorAll<HTMLButtonElement>('.brief-filters button'),
  ].find((b) => b.textContent?.startsWith('Unread'))!;
  act(() => unreadFilter.click());
  const rows = [...container.querySelectorAll<HTMLElement>('.file-list-entry')];
  expect(rows).toHaveLength(2);

  // Open the first unread brief in-place -> pager reflects the 2-item Unread series.
  await act(async () => rows[0].click());
  expect(container.querySelector('.brief-bar-position')?.textContent).toBe('1 / 2');

  // Archiving brief1 advances straight to brief3 (skipping already-read brief2).
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Archive"]')!.click(),
  );
  expect(workflow).toHaveBeenCalledWith('worker', 'set_brief_state', {
    id: brief1.id,
    archived: true,
  });
  expect(container.querySelector('.brief-bar-owner')?.textContent).toContain('Chief of Staff');

  // Archiving the last brief in the series returns cleanly to the Briefs list with Unread filter intact.
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Archive"]')!.click(),
  );
  expect(container.querySelector('.brief-list:not([hidden])')).not.toBeNull();
  const activeFilter = [
    ...container.querySelectorAll<HTMLButtonElement>('.brief-filters button'),
  ].find((b) => b.getAttribute('aria-pressed') === 'true');
  expect(activeFilter?.textContent).toContain('Unread');
});

it('shows Back to briefs even when an in-place brief is unavailable, and keeps workspace/navigation keys distinct', async () => {
  vi.mocked(workflow).mockImplementation((_threadId, operation) => {
    if (operation === 'plan') return Promise.reject(new Error('Brief not found'));
    if (operation === 'plans') return Promise.resolve({ plans: [] });
    return Promise.resolve({});
  });
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs', briefId: 'missing-brief', briefThreadId: chief.id }],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  const backButton = container.querySelector<HTMLButtonElement>(
    '.brief-bar button[aria-label="Back to briefs"]',
  );
  expect(backButton).not.toBeNull();
  act(() => backButton!.click());
  expect(container.querySelector('.brief-list:not([hidden])')).not.toBeNull();

  // Standalone unavailable brief tab also exposes "Go to Briefs".
  await act(async () => root.unmount());
  localStorage.clear();
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [
        {
          id: 'plan:missing-brief',
          kind: 'plan',
          artifactId: 'missing-brief',
          threadId: chief.id,
          artifactKind: 'brief',
        },
      ],
      active: 'plan:missing-brief',
      document: '',
    }),
  );
  root = createRoot(container);
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
  const goToBriefs = container.querySelector<HTMLButtonElement>(
    '.brief-bar button[aria-label="Go to Briefs"]',
  );
  expect(goToBriefs).not.toBeNull();
  act(() => goToBriefs!.click());
  expect(document.getElementById('tab-briefs')?.getAttribute('aria-selected')).toBe('true');

  // Verify openTab clears briefId on list return and navigation distinguishes list vs in-place brief.
  const inPlace = openTab(emptyWorkspace, {
    id: 'briefs',
    kind: 'briefs',
    briefId: 'b1',
    briefThreadId: 'chief',
  });
  expect(inPlace.tabs[0]).toMatchObject({ kind: 'briefs', briefId: 'b1' });
  const returned = openTab(inPlace, { id: 'briefs', kind: 'briefs' });
  expect(returned.tabs[0]).toEqual({ id: 'briefs', kind: 'briefs' });
  localStorage.clear();
  const nav = createNavigation({ thread: 'chief', document: returned.tabs[0] }, localStorage);
  nav.navigate({ thread: 'chief', document: inPlace.tabs[0] });
  expect(nav.getState().back).toHaveLength(1);
  expect(nav.go('back')).toBe(true);
  expect(nav.getState().current.location.document).toEqual({ id: 'briefs', kind: 'briefs' });
});

it('opens a brief directly in a new standalone tab from the row Open in new tab icon', async () => {
  mockBriefWorkflow();
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs' }],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Open Morning brief in new tab"]')!
      .click(),
  );
  expect(document.getElementById(`tab-plan:${brief1.id}`)?.textContent).toBe('Morning brief');
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
});

it('preserves unsaved source-editor edits when clicking Move to new tab before the 250 ms draft timer fires', async () => {
  vi.useFakeTimers();
  try {
    mockBriefWorkflow();
    localStorage.setItem(
      `river-pilot-workspace-${chief.id}`,
      JSON.stringify({
        tabs: [
          { id: 'briefs', kind: 'briefs', briefId: brief1.id, briefThreadId: brief1.threadId },
        ],
        active: 'briefs',
        document: '',
      }),
    );
    // Start in editor mode for this brief so the title input is editable immediately.
    const draftKey = `river-pilot-plan-draft-${brief1.threadId}-${brief1.id}`;
    localStorage.setItem(`${draftKey}-view`, 'editor');

    const actionsHost = document.createElement('div');
    document.body.append(actionsHost);
    try {
      await act(async () =>
        root.render(
          <RecordPane
            save={vi.fn()}
            finish={vi.fn()}
            actionsTarget={actionsHost}
            config={defaultConfig}
            warps={[warp]}
            threads={[chief, worker]}
            reveal={() => {}}
            thread={chief}
            openPalette={() => {}}
            fail={() => {}}
            select={() => {}}
            dates={{ from: '', to: '' }}
            setDates={() => {}}
          />,
        ),
      );

      const sourceInput = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Brief source"]',
      )!;
      expect(sourceInput.value).toContain('# Morning');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      act(() => {
        setter.call(sourceInput, '# Morning\n\nUnsaved edit before 250ms debounce');
        sourceInput.dispatchEvent(new Event('input', { bubbles: true }));
      });
      // Do NOT advance timers: the 250 ms debounce has not fired yet.
      expect(localStorage.getItem(draftKey)).toBeNull();

      await act(async () =>
        container
          .querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Move to new tab"]')!
          .click(),
      );

      expect(document.getElementById(`tab-plan:${brief1.id}`)).not.toBeNull();
      const movedInput = container.querySelector<HTMLTextAreaElement>(
        '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
      )!;
      expect(movedInput.value).toBe('# Morning\n\nUnsaved edit before 250ms debounce');
    } finally {
      actionsHost.remove();
    }
  } finally {
    vi.useRealTimers();
  }
});

it('keeps one synchronized draft when the same brief is open in both inline Briefs and a standalone tab across edit, switch, and save', async () => {
  let savedText = brief1.text;
  let savedRevision = brief1.revision;
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const payload = input as { id?: string; plan?: string; name?: string } | undefined;
    if (operation === 'plan' && payload?.id === brief1.id) {
      return Promise.resolve({ ...brief1, text: savedText, revision: savedRevision });
    }
    if (operation === 'plans') {
      return Promise.resolve({
        plans: [
          {
            id: brief1.id,
            threadId: brief1.threadId,
            kind: 'brief' as const,
            title: brief1.title,
            summary: brief1.summary,
            revision: savedRevision,
            at: brief1.at,
            unread: false,
            archived: false,
          },
        ],
      });
    }
    if (operation === 'update_note') {
      savedText = String(payload?.plan ?? savedText);
      savedRevision += 1;
      return Promise.resolve({ ...brief1, text: savedText, revision: savedRevision });
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  const draftKey = `river-pilot-plan-draft-${brief1.threadId}-${brief1.id}`;
  localStorage.setItem(`${draftKey}-view`, 'editor');
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [
        { id: 'briefs', kind: 'briefs', briefId: brief1.id, briefThreadId: brief1.threadId },
        {
          id: `plan:${brief1.id}`,
          kind: 'plan',
          artifactId: brief1.id,
          threadId: brief1.threadId,
          artifactKind: 'brief',
        },
      ],
      active: 'briefs',
      document: '',
    }),
  );

  const actionsHost = document.createElement('div');
  document.body.append(actionsHost);
  try {
    await act(async () =>
      root.render(
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={actionsHost}
          config={defaultConfig}
          warps={[warp]}
          threads={[chief, worker]}
          reveal={() => {}}
          thread={chief}
          openPalette={() => {}}
          fail={() => {}}
          select={() => {}}
          dates={{ from: '', to: '' }}
          setDates={() => {}}
        />,
      ),
    );

    // Only one PlanPane editor is mounted at a time even though both tabs hold brief1.
    expect(container.querySelectorAll('textarea[aria-label="Brief source"]')).toHaveLength(1);

    // Edit inline in Briefs tab (without waiting for the 250 ms timer).
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    const inlineInput = container.querySelector<HTMLTextAreaElement>(
      '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
    )!;
    act(() => {
      setter.call(inlineInput, '# Morning\n\nInline edit');
      inlineInput.dispatchEvent(new Event('input', { bubbles: true }));
    });

    // Switch to the standalone tab: it immediately reflects the inline edit (no stale content).
    await act(async () => {
      document.getElementById(`tab-plan:${brief1.id}`)!.click();
    });
    expect(container.querySelectorAll('textarea[aria-label="Brief source"]')).toHaveLength(1);
    const standaloneInput = container.querySelector<HTMLTextAreaElement>(
      '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
    )!;
    expect(standaloneInput.value).toBe('# Morning\n\nInline edit');

    // Append another edit in the standalone tab and save via Cmd+S.
    act(() => {
      setter.call(standaloneInput, '# Morning\n\nInline edit + standalone edit');
      standaloneInput.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 's', metaKey: true, bubbles: true, cancelable: true }),
      );
    });
    await vi.waitFor(() => {
      expect(workflow).toHaveBeenCalledWith(
        'worker',
        'update_note',
        expect.objectContaining({
          id: brief1.id,
          plan: '# Morning\n\nInline edit + standalone edit',
        }),
      );
    });

    // Switching back to the inline Briefs tab shows the saved combined text (no stale draft).
    await act(async () => {
      document.getElementById('tab-briefs')!.click();
    });
    const backInlineInput = container.querySelector<HTMLTextAreaElement>(
      '.workspace-panel:not([hidden]) textarea[aria-label="Brief source"]',
    )!;
    expect(backInlineInput.value).toBe('# Morning\n\nInline edit + standalone edit');
  } finally {
    actionsHost.remove();
  }
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function briefSummaryOf(brief: Artifact) {
  return {
    id: brief.id,
    threadId: brief.threadId,
    kind: 'brief' as const,
    title: brief.title,
    summary: brief.summary,
    revision: brief.revision,
    at: brief.at,
    unread: brief.unread,
    archived: brief.archived,
  };
}

it('keeps the Briefs tab titled "Briefs" while seeding persistent BriefBar immediately on frame 1, uses the brief title for standalone tabs, and never shows "Loading plan…"', async () => {
  const pendingPlans = new Map<string, ReturnType<typeof deferred<Artifact | null>>>();
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') {
      return Promise.resolve({ plans: [brief1, brief2, brief3].map(briefSummaryOf) });
    }
    if (operation === 'plan' && id) {
      const gate = deferred<Artifact | null>();
      pendingPlans.set(id, gate);
      return gate.promise;
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({ tabs: [{ id: 'briefs', kind: 'briefs' }], active: 'briefs', document: '' }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  // Open cold brief1 in-place while its `plan` IPC fetch is held pending:
  // the main Briefs tab stays titled "Briefs" while the persistent BriefBar shows the brief title immediately.
  await act(async () => container.querySelector<HTMLElement>('.file-list-entry')!.click());

  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  const bar = container.querySelector('.brief-bar')!;
  expect(bar).not.toBeNull();
  expect(bar.querySelector('button[aria-label="Back to briefs"]')).not.toBeNull();
  expect(bar.querySelector('.brief-bar-title')?.textContent).toBe('Morning brief');
  expect(bar.querySelector('.brief-bar-position')?.textContent).toBe('1 / 3');
  expect(bar.querySelector('.warp-tag')?.textContent).toBe('Devbox Infrastructure');
  expect(bar.querySelector('.brief-bar-owner')?.textContent).toContain('Kernel Bench');
  expect(
    bar.querySelector<HTMLButtonElement>('button[aria-label="Previous brief"]')!.disabled,
  ).toBe(true);
  expect(bar.querySelector<HTMLButtonElement>('button[aria-label="Next brief"]')!.disabled).toBe(
    false,
  );
  expect(container.textContent).toContain('Loading brief…');
  expect(container.textContent).not.toContain('Loading plan…');
  // Unread brief must NOT be marked read while its body is still loading.
  expect(workflow).not.toHaveBeenCalledWith('worker', 'set_brief_state', {
    id: brief1.id,
    unread: false,
  });

  // Resolving the cold fetch keeps the exact same `.brief-bar` DOM node mounted
  // and only then marks the unread brief as read.
  await act(async () => pendingPlans.get(brief1.id)!.resolve({ ...brief1 }));
  expect(container.querySelector('.brief-bar')).toBe(bar);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(container.textContent).not.toContain('Loading brief…');
  expect(container.textContent).not.toContain('Loading plan…');
  expect(workflow).toHaveBeenCalledWith('worker', 'set_brief_state', {
    id: brief1.id,
    unread: false,
  });

  // Returning to the list and opening cold brief2 in a new tab uses brief2's title on frame 1
  // while the Briefs tab remains titled "Briefs".
  act(() => bar.querySelector<HTMLButtonElement>('button[aria-label="Back to briefs"]')!.click());
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('button[aria-label="Open Earlier brief in new tab"]')!
      .click(),
  );
  expect(document.getElementById(`tab-plan:${brief2.id}`)?.textContent).toBe('Earlier brief');
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
});

it('rapid cycling A -> B -> C while B is pending keeps BriefBar mounted, never marks unseen B read, and ignores stale B resolution over C', async () => {
  const unreadBrief2: Artifact = { ...brief2, unread: true };
  const gates = new Map<string, ReturnType<typeof deferred<Artifact | null>>>();
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') {
      return Promise.resolve({ plans: [brief1, unreadBrief2, brief3].map(briefSummaryOf) });
    }
    if (operation === 'plan' && id) {
      if (id === brief1.id) return Promise.resolve({ ...brief1 });
      const gate = gates.get(id) ?? deferred<Artifact | null>();
      gates.set(id, gate);
      return gate.promise;
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({ tabs: [{ id: 'briefs', kind: 'briefs' }], active: 'briefs', document: '' }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  // Open A (brief1, resolves immediately) and capture the persistent BriefBar element.
  await act(async () => container.querySelector<HTMLElement>('.file-list-entry')!.click());
  const barNode = container.querySelector('.brief-bar')!;
  expect(barNode.querySelector('.brief-bar-title')?.textContent).toBe('Morning brief');

  // Step A -> B while B is held pending.
  await act(async () =>
    barNode.querySelector<HTMLButtonElement>('button[aria-label="Next brief"]')!.click(),
  );
  expect(container.querySelector('.brief-bar')).toBe(barNode);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(barNode.querySelector('.brief-bar-title')?.textContent).toBe('Earlier brief');
  expect(barNode.querySelector('.brief-bar-position')?.textContent).toBe('2 / 3');
  expect(container.textContent).toContain('Loading brief…');
  expect(container.textContent).not.toContain('Loading plan…');

  // Step B -> C via keyboard `]` while B is STILL pending.
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: ']', bubbles: true }));
  });
  expect(container.querySelector('.brief-bar')).toBe(barNode);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(barNode.querySelector('.brief-bar-title')?.textContent).toBe('Oldest active brief');
  expect(barNode.querySelector('.brief-bar-position')?.textContent).toBe('3 / 3');

  // Resolve C first, then resolve stale B out of order: C must remain active and intact.
  await act(async () => gates.get(brief3.id)!.resolve({ ...brief3 }));
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Oldest');

  await act(async () => gates.get(brief2.id)!.resolve({ ...unreadBrief2 }));
  expect(container.querySelector('.brief-bar')).toBe(barNode);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(barNode.querySelector('.brief-bar-title')?.textContent).toBe('Oldest active brief');
  expect(barNode.querySelector('.brief-bar-position')?.textContent).toBe('3 / 3');
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Oldest');
  expect(container.querySelector('.plan-preview')?.textContent).not.toContain('Earlier');
  // Unseen brief B was cycled past while loading, so it must NOT have been marked read.
  expect(workflow).not.toHaveBeenCalledWith(unreadBrief2.threadId, 'set_brief_state', {
    id: unreadBrief2.id,
    unread: false,
  });

  // Stepping back to B hits the cache warmed by B's late response with zero loading state
  // and now marks B read since its body is rendered and visible.
  await act(async () =>
    barNode.querySelector<HTMLButtonElement>('button[aria-label="Previous brief"]')!.click(),
  );
  expect(container.querySelector('.brief-bar')).toBe(barNode);
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(barNode.querySelector('.brief-bar-title')?.textContent).toBe('Earlier brief');
  expect(container.textContent).not.toContain('Loading brief…');
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Earlier');
  expect(workflow).toHaveBeenCalledWith(unreadBrief2.threadId, 'set_brief_state', {
    id: unreadBrief2.id,
    unread: false,
  });
});

it('proactively prefetches adjacent cold briefs so stepping Next renders full body immediately with zero loading state', async () => {
  const brief4: Artifact = {
    id: 'brief-4',
    threadId: 'chief',
    kind: 'brief',
    title: 'Fourth brief',
    summary: 'Followup',
    text: '# Fourth body',
    revision: 1,
    at: '2026-12-04T15:05:00Z',
    unread: false,
    archived: false,
  };
  const planCalls: string[] = [];
  const gates = new Map<string, ReturnType<typeof deferred<Artifact | null>>>();
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') {
      return Promise.resolve({ plans: [brief1, brief2, brief3, brief4].map(briefSummaryOf) });
    }
    if (operation === 'plan' && id) {
      planCalls.push(id);
      const gate = deferred<Artifact | null>();
      gates.set(id, gate);
      return gate.promise;
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs', briefId: brief1.id, briefThreadId: brief1.threadId }],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  // While user-selected brief1 is pending, background prefetch yields priority to brief1.
  expect(planCalls).toEqual([brief1.id]);

  // Once brief1 finishes, proactive prefetch starts for adjacent cold briefs (brief2, brief3).
  await act(async () => gates.get(brief1.id)!.resolve({ ...brief1 }));
  expect(planCalls).toContain(brief2.id);
  expect(planCalls).toContain(brief3.id);

  // Warm brief2 in the background, then step Next: full body renders at once with no loading state
  // and no duplicate IPC request for brief2.
  const brief2CallsBefore = planCalls.filter((id) => id === brief2.id).length;
  await act(async () => gates.get(brief2.id)!.resolve({ ...brief2 }));
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[aria-label="Next brief"]')!.click(),
  );
  expect(container.textContent).not.toContain('Loading brief…');
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Earlier');
  expect(planCalls.filter((id) => id === brief2.id)).toHaveLength(brief2CallsBefore);
});

it('refreshes a newer brief revision in the background without flashing a loading state over cached content', async () => {
  let indexRevision = 2;
  let indexTitle = brief1.title;
  const rev3Gate = deferred<Artifact | null>();
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') {
      return Promise.resolve({
        plans: [
          { ...briefSummaryOf(brief1), revision: indexRevision, title: indexTitle },
          briefSummaryOf(brief2),
        ],
      });
    }
    if (operation === 'plan' && id === brief1.id) {
      if (indexRevision === 2) {
        return Promise.resolve({ ...brief1, revision: 2, text: '# Morning\n\nRevision two body' });
      }
      return rev3Gate.promise;
    }
    if (operation === 'plan' && id === brief2.id) return Promise.resolve({ ...brief2 });
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [{ id: 'briefs', kind: 'briefs', briefId: brief1.id, briefThreadId: brief1.threadId }],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  expect(container.querySelector('.plan-preview')?.textContent).toContain('Revision two body');

  // Bump revision in the index and notify via rowsStore; hold the rev-3 body fetch pending.
  indexRevision = 3;
  indexTitle = 'Morning brief v3';
  await act(async () => {
    rowsStore.apply({
      entries: [
        { tbl: 'artifacts', key: brief1.id, thread: brief1.threadId, seq: 9001, row: { body: {} } },
      ],
      through: 9001,
    });
  });

  // Cached rev-2 body remains visible with zero loading flash while rev-3 loads in background.
  expect(container.textContent).not.toContain('Loading brief…');
  expect(container.textContent).not.toContain('Loading plan…');
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Revision two body');
  expect(document.getElementById('tab-briefs')?.textContent).toBe('Briefs');
  expect(container.querySelector('.brief-bar-title')?.textContent).toBe('Morning brief v3');

  // Once rev-3 resolves, the preview updates seamlessly in place.
  await act(async () =>
    rev3Gate.resolve({
      ...brief1,
      revision: 3,
      title: 'Morning brief v3',
      text: '# Morning\n\nRevision three body',
    }),
  );
  expect(container.querySelector('.plan-preview')?.textContent).toContain('Revision three body');
});

it('keeps a stable BriefBar shell and brief-specific loading copy when opening a cold brief:<id> link before the index loads', async () => {
  vi.mocked(workflow).mockImplementation(() => new Promise(() => {}));
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [
        {
          id: 'plan:unindexed-brief',
          kind: 'plan',
          artifactId: 'unindexed-brief',
          threadId: chief.id,
          artifactKind: 'brief',
        },
      ],
      active: 'plan:unindexed-brief',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  expect(container.querySelector('.brief-bar button[aria-label="Go to Briefs"]')).not.toBeNull();
  expect(container.textContent).toContain('Loading brief…');
  expect(container.textContent).not.toContain('Loading plan…');
});

it('preserves Briefs tab pin state and bulk-close protection when clicking Move to new tab', async () => {
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') {
      return Promise.resolve({ plans: [brief1].map(briefSummaryOf) });
    }
    if (operation === 'plan' && id === brief1.id) {
      return Promise.resolve({ ...brief1 });
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [
        {
          id: 'briefs',
          kind: 'briefs',
          briefId: brief1.id,
          briefThreadId: brief1.threadId,
          pinned: true,
        },
        { id: 'work', kind: 'work', pinned: true },
        { id: 'plans', kind: 'plans' },
      ],
      active: 'briefs',
      document: '',
    }),
  );

  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );

  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Move to new tab"]')!
      .click(),
  );

  const tabs = [...container.querySelectorAll<HTMLElement>('.editor-tab')];
  expect(tabs.map((el) => el.dataset.tab)).toEqual([
    'briefs',
    'work',
    'plans',
    `plan:${brief1.id}`,
  ]);
  expect(tabs[0].classList.contains('pinned')).toBe(true);
  expect(tabs[1].classList.contains('pinned')).toBe(true);
  expect(tabs[3].classList.contains('pinned')).toBe(false);

  // Close other tabs from the new standalone brief tab must keep pinned Briefs and Work Log open.
  await act(async () => {
    tabs[3].dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
  });
  const closeOthers = [
    ...document.querySelectorAll<HTMLButtonElement>('.editor-tab-menu [role="menuitem"]'),
  ].find((button) => button.textContent?.trim() === 'Close other tabs')!;
  expect(closeOthers.disabled).toBe(false);
  await act(async () => closeOthers.click());

  const remaining = [...container.querySelectorAll<HTMLElement>('.editor-tab')];
  expect(remaining.map((el) => el.dataset.tab)).toEqual(['briefs', 'work', `plan:${brief1.id}`]);
  expect(remaining[0].classList.contains('pinned')).toBe(true);
});

it('soft-wraps long code lines, the summary, and table cells in an opened brief, and copies a wrapped block as its source lines', async () => {
  const command = `curl -fsSL https://downloads.example.com/${'release/'.repeat(24)}install.sh | sh`;
  const indented = `    --token=${'x'.repeat(180)}`;
  const wide: Artifact = {
    ...brief1,
    summary: `Logs under ${'/var/log/pilot/'.repeat(16)}`,
    text: [
      '# Wide',
      '',
      '```sh',
      command,
      indented,
      '```',
      '',
      '| Path |',
      '| --- |',
      `| ${'/workspace/scratch'.repeat(16)} |`,
    ].join('\n'),
  };
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plan' && id === wide.id) return Promise.resolve({ ...wide });
    if (operation === 'plans') {
      return Promise.resolve({
        plans: [
          {
            id: wide.id,
            threadId: wide.threadId,
            kind: 'brief' as const,
            title: wide.title,
            summary: wide.summary,
            revision: wide.revision,
            at: wide.at,
            unread: wide.unread,
            archived: wide.archived,
          },
        ],
      });
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({ tabs: [{ id: 'briefs', kind: 'briefs' }], active: 'briefs', document: '' }),
  );
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await act(async () =>
      root.render(
        <RecordPane
          save={vi.fn()}
          finish={vi.fn()}
          actionsTarget={document.body as HTMLDivElement}
          config={defaultConfig}
          warps={[warp]}
          threads={[chief, worker]}
          reveal={() => {}}
          thread={chief}
          openPalette={() => {}}
          fail={() => {}}
          select={() => {}}
          dates={{ from: '', to: '' }}
          setDates={() => {}}
        />,
      ),
    );
    await act(async () => container.querySelector<HTMLElement>('.file-list-entry')!.click());
    await act(async () => vi.dynamicImportSettled());

    const preview = container.querySelector<HTMLElement>('.plan-preview')!;
    const pre = preview.querySelector('pre')!;
    const source = `${command}\n${indented}\n`;
    expect(pre.textContent).toBe(source);
    // Code keeps its line breaks and indentation and breaks a line too long for the pane.
    expect(getComputedStyle(pre).whiteSpace).toBe('pre-wrap');
    expect(getComputedStyle(pre).overflowWrap).toBe('anywhere');
    // So does an unbroken path in the summary or in a table cell.
    expect(getComputedStyle(preview.querySelector('.plan-overview')!).overflowWrap).toBe(
      'anywhere',
    );
    expect(getComputedStyle(preview.querySelector('table')!).overflowWrap).toBe('anywhere');

    // Selecting the wrapped block and copying it gives back the source lines, with no break added.
    const range = document.createRange();
    range.selectNodeContents(pre);
    const selection = document.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
    const copied = new Map<string, string>();
    const event = new Event('copy', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { setData: (type: string, value: string) => copied.set(type, value) },
    });
    pre.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    expect(copied.get('text/plain')).toBe(source);
    expect(copied.has('text/html')).toBe(false);
  } finally {
    style.remove();
  }
});

it('downloads a brief from the toolbar and from the menu of its tab while another tab is showing', async () => {
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plans') return Promise.resolve({ plans: [brief1].map(briefSummaryOf) });
    if (operation === 'plan' && id === brief1.id) return Promise.resolve({ ...brief1 });
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });
  vi.mocked(invoke).mockReset();
  vi.mocked(invoke).mockResolvedValue('/saved');
  localStorage.setItem(
    `river-pilot-workspace-${chief.id}`,
    JSON.stringify({
      tabs: [
        {
          id: `plan:${brief1.id}`,
          kind: 'plan',
          artifactId: brief1.id,
          threadId: brief1.threadId,
          artifactKind: 'brief',
        },
        { id: 'work', kind: 'work' },
      ],
      active: `plan:${brief1.id}`,
      document: '',
    }),
  );
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[warp]}
        threads={[chief, worker]}
        reveal={() => {}}
        thread={chief}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
  const name = asciiJson(briefFileName(brief1.title, brief1.at, 'md'));
  const savedNames = () =>
    vi
      .mocked(invoke)
      .mock.calls.filter(([command]) => command === 'save_file')
      .map((call) => (call[2] as { headers: Record<string, string> }).headers['x-file-name']);

  const choose = (menu: string) =>
    act(async () =>
      [...document.querySelectorAll<HTMLButtonElement>(`${menu} [role="menuitem"]`)]
        .find((button) => button.textContent?.trim() === 'Download as Markdown')!
        .click(),
    );
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.brief-bar button[aria-label="Download"]')!.click(),
  );
  await choose('[role="menu"][aria-label="Download"]');
  await vi.waitFor(() => expect(savedNames()).toEqual([name]));

  const tabs = [...container.querySelectorAll<HTMLElement>('.editor-tab')];
  await act(async () => tabs[1].querySelector<HTMLButtonElement>('[role="tab"]')!.click());
  await act(async () => {
    tabs[0].dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
  });
  await choose('.editor-tab-menu');
  await vi.waitFor(() => expect(savedNames()).toEqual([name, name]));
});
