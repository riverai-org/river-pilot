// @vitest-environment jsdom
import { act, StrictMode, useMemo, useSyncExternalStore } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RecordPane } from '../src/RecordPane';
import {
  clearLeakedGlobalViews,
  createNavigation,
  GLOBAL_VIEWS_CLEARED_KEY,
  NavigationContext,
  savedThreadLocation,
  type NavigateOptions,
  type Navigation,
} from '../src/navigation';
import type { FilePreview } from '../src/fileBuffer';
import { defaultConfig, type Artifact, type Thread } from '../src/types';
import {
  OPEN_MACHINE_FILE,
  type LinkFiles,
  type MachineFileRequest,
  type WorkspaceState,
  type WorkspaceTab,
} from '../src/workspace';
import { setHostsForTest } from '../src/hosts';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/PlanEditor', () => ({ default: () => null }));
vi.mock('../src/PlanList', () => ({ PlanList: () => null }));
const planIndex = vi.hoisted(() => ({ index: undefined as unknown, enabled: [] as boolean[] }));
vi.mock('../src/planStore', () => ({
  usePlanIndex: (enabled: boolean) => {
    planIndex.enabled.push(enabled);
    return { index: planIndex.index, error: '', retry: () => {} };
  },
  usePlans: () => ({ plan: () => ({ error: '', offline: false }), retry: () => {} }),
}));
// The props the workspace pane gives the views it hosts, for following their links.
const shown = vi.hoisted(() => ({
  board: undefined as undefined | { filesOf(threadId: string): LinkFiles },
  editor: undefined as
    undefined | { openDocument(path: string): void; location?: { line: number; column: number } },
}));
vi.mock('../src/StatusBoard', () => ({
  StatusBoard: (props: typeof shown.board) => {
    shown.board = props;
    return null;
  },
}));
vi.mock('../src/FileEditor', () => ({
  default: (props: typeof shown.editor) => {
    shown.editor = props;
    return null;
  },
}));
vi.mock('../src/ThreadInstructions', () => ({
  ThreadInstructions: () => null,
  Scratchpad: () => null,
}));

const instructions: WorkspaceTab = { id: 'instructions', kind: 'instructions' };
const scratchpad: WorkspaceTab = { id: 'scratchpad', kind: 'scratchpad' };
const thread: Thread = {
  id: 'a',
  title: 'Thread A',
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
const otherThread: Thread = { ...thread, id: 'b', title: 'Thread B' };
const preview: FilePreview = { kind: 'binary', path: '/repo/result.bin' };
const fail = vi.fn();
/** The calls that reached the backend's workflows, apart from any other the window made. */
const workflowCalls = () =>
  vi.mocked(invoke).mock.calls.filter(([command]) => command === 'workflow');
let container: HTMLDivElement;
let root: Root;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

function Workspace({
  history,
  threads,
  reveal = () => {},
}: {
  history: Navigation;
  threads: Thread[];
  reveal?(): void;
}) {
  const { current: entry } = useSyncExternalStore(history.subscribe, history.getState);
  const navigation = useMemo(() => ({ history, entry }), [history, entry]);
  const selected = threads.find((thread) => thread.id === entry.location.thread);
  return (
    <NavigationContext value={navigation}>
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        key={selected?.id ?? ''}
        actionsTarget={null}
        config={defaultConfig}
        warps={[]}
        threads={threads}
        reveal={reveal}
        thread={selected}
        openPalette={() => {}}
        fail={fail}
        select={(id) => history.navigate({ thread: id })}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />
    </NavigationContext>
  );
}

async function render(history: Navigation, threads = [thread, otherThread], reveal?: () => void) {
  await act(async () =>
    root.render(<Workspace history={history} threads={threads} reveal={reveal} />),
  );
}

function activeTab() {
  return container.querySelector('[role="tab"][aria-selected="true"]')?.id;
}

function savedWorkspace(id = thread.id): WorkspaceState {
  return JSON.parse(localStorage.getItem(`river-pilot-workspace-${id}`)!);
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  localStorage.clear();
  sessionStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  shown.board = undefined;
  shown.editor = undefined;
  planIndex.index = undefined;
  planIndex.enabled = [];
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

describe('workspace navigation and backend document requests', () => {
  it.each<{ document: string; tab: WorkspaceTab }>([
    { document: 'instructions', tab: instructions },
    { document: 'scratchpad', tab: scratchpad },
    {
      document: 'artifact:plan-a',
      tab: { id: 'plan:plan-a', kind: 'plan', artifactId: 'plan-a', threadId: thread.id },
    },
  ])(
    'reveals the current $document from History on a repeated backend request',
    async ({ document, tab }) => {
      const history = createNavigation({ thread: otherThread.id }, sessionStorage);
      history.navigate({ thread: thread.id, document: tab });
      const requestedThread = { ...thread, document };
      await render(history, [requestedThread, otherThread]);
      expect(activeTab()).toBe(`tab-${tab.id}`);
      expect(savedWorkspace().document).toBe(document);
      await act(async () =>
        history.navigate({ ...history.getState().current.location, destination: 'history' }),
      );
      const hidden = history.getState();
      expect(hidden.current.location.destination).toBe('history');
      const onOpen = vi
        .mocked(listen)
        .mock.calls.find(([name]) => name === 'river-pilot-open-document')![1];

      await act(async () =>
        onOpen({ event: 'river-pilot-open-document', id: 1, payload: thread.id }),
      );
      const revealed = history.getState();
      expect(revealed.current.location).toEqual({
        thread: thread.id,
        document: tab,
        destination: undefined,
      });
      expect(activeTab()).toBe(`tab-${tab.id}`);
      expect(revealed.back).toEqual([...hidden.back, { ...hidden.current, view: {} }]);
      expect(revealed.forward).toEqual([]);
      await render(history, [requestedThread, otherThread]);
      expect(history.getState()).toBe(revealed);
      await act(async () =>
        onOpen({ event: 'river-pilot-open-document', id: 2, payload: thread.id }),
      );
      expect(history.getState()).toBe(revealed);
      await act(async () => history.go('back'));
      expect(history.getState().current).toEqual({ ...hidden.current, view: {} });
      expect(history.getState().current.location.destination).toBe('history');
      expect(fail).not.toHaveBeenCalled();
      expect(invoke).not.toHaveBeenCalled();
    },
  );

  it.each(['resolve', 'reject'] as const)(
    'consumes a stale preview %s without changing restored navigation or either stack',
    async (outcome) => {
      const pending = deferred<FilePreview>();
      vi.mocked(invoke).mockReturnValue(pending.promise);
      const history = createNavigation({ thread: thread.id }, sessionStorage);
      history.navigate({ thread: thread.id, document: instructions });
      history.navigate({ thread: thread.id, document: scratchpad });
      const requestedThread = { ...thread, document: '/repo/result.bin' };
      await render(history, [requestedThread]);
      expect(invoke).toHaveBeenCalledExactlyOnceWith('preview_document', {
        path: '/repo/result.bin',
        cwd: '/repo',
      });
      expect(activeTab()).toBe('tab-scratchpad');

      await act(async () => history.go('back'));
      const restored = history.getState();
      expect(restored.back).toHaveLength(1);
      expect(restored.forward).toHaveLength(1);
      expect(activeTab()).toBe('tab-instructions');
      await act(async () => {
        if (outcome === 'resolve') pending.resolve(preview);
        else pending.reject(new Error('Preview failed after navigation'));
      });

      expect(history.getState()).toBe(restored);
      expect(activeTab()).toBe('tab-instructions');
      expect(savedWorkspace().document).toBe(requestedThread.document);
      expect(savedWorkspace().tabs.map((tab) => tab.id)).not.toContain('file:/repo/result.bin');
      expect(fail).not.toHaveBeenCalled();
      await act(async () => history.go('forward'));
      expect(activeTab()).toBe('tab-scratchpad');
      await render(history, [requestedThread]);
      expect(invoke).toHaveBeenCalledTimes(1);
    },
  );

  it('keeps intervening tab changes and matching history when a pending plan save finishes', async () => {
    const pending = deferred<Artifact>();
    vi.mocked(invoke).mockReturnValue(pending.promise);
    localStorage.setItem(
      `river-pilot-workspace-${thread.id}`,
      JSON.stringify({ tabs: [instructions], active: instructions.id, document: '' }),
    );
    const draft: WorkspaceTab = { id: 'new-plan:a', kind: 'new-plan', threadId: thread.id };
    const history = createNavigation({ thread: thread.id, document: instructions }, sessionStorage);
    history.navigate({ thread: thread.id, document: draft });
    await act(async () =>
      root.render(
        <StrictMode>
          <Workspace history={history} threads={[thread]} />
        </StrictMode>,
      ),
    );
    await act(async () =>
      container
        .querySelector('.plan-session')!
        .dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true })),
    );
    // The save shortcut is also counted for usage analytics, on a call of its own.
    expect(workflowCalls()).toEqual([
      [
        'workflow',
        {
          threadId: thread.id,
          operation: 'create_plan',
          input: expect.objectContaining({ plan: expect.any(String) }),
        },
      ],
    ]);
    await act(async () =>
      container.querySelector<HTMLButtonElement>('[aria-label="Close Instructions"]')!.click(),
    );
    await act(async () => history.navigate({ thread: thread.id, document: scratchpad }));
    expect(savedWorkspace().tabs.map((tab) => tab.id)).toEqual([draft.id, scratchpad.id]);
    const before = history.getState();
    const saved = {
      id: 'saved-plan',
      threadId: thread.id,
      kind: 'plan',
      revision: 1,
      title: 'Saved plan',
      summary: '',
      text: '# Plan\n\n',
      state: 'active',
      at: '2026-10-27T00:00:00Z',
    } as Artifact;
    await act(async () => pending.resolve(saved));
    const plan: WorkspaceTab = {
      id: `plan:${saved.id}`,
      kind: 'plan',
      artifactId: saved.id,
      threadId: thread.id,
      artifactKind: 'plan',
    };
    expect(savedWorkspace()).toEqual({ tabs: [scratchpad, plan], active: plan.id, document: '' });
    expect(activeTab()).toBe(`tab-${plan.id}`);
    expect(history.getState().current.location.document).toEqual(plan);
    expect(history.getState().back).toBe(before.back);
    expect(history.getState().forward).toBe(before.forward);
    expect(fail).not.toHaveBeenCalled();
  });

  it.each([false, true])(
    'ignores a saved-plan callback from an unmounted pane after switching threads (return: %s)',
    async (returnToThread) => {
      const pending = deferred<Artifact>();
      vi.mocked(invoke).mockReturnValue(pending.promise);
      const draft: WorkspaceTab = { id: 'new-plan:a', kind: 'new-plan', threadId: thread.id };
      const history = createNavigation({ thread: thread.id, document: draft }, sessionStorage);
      await act(async () =>
        root.render(
          <StrictMode>
            <Workspace history={history} threads={[thread, otherThread]} />
          </StrictMode>,
        ),
      );
      await act(async () =>
        container
          .querySelector('.plan-session')!
          .dispatchEvent(new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true })),
      );
      // The save shortcut is also counted for usage analytics, on a call of its own.
      expect(workflowCalls()).toEqual([
        [
          'workflow',
          {
            threadId: thread.id,
            operation: 'create_plan',
            input: expect.objectContaining({ plan: expect.any(String) }),
          },
        ],
      ]);
      await act(async () => history.navigate({ thread: otherThread.id, document: scratchpad }));
      if (returnToThread)
        await act(async () => history.navigate({ thread: thread.id, document: scratchpad }));
      const before = history.getState();
      const originalWorkspace = savedWorkspace(thread.id);
      const otherWorkspace = savedWorkspace(otherThread.id);
      expect(activeTab()).toBe('tab-scratchpad');

      await act(async () =>
        pending.resolve({
          id: 'saved-plan',
          threadId: thread.id,
          kind: 'plan',
          revision: 1,
          title: 'Saved plan',
          summary: '',
          text: '# Plan\n\n',
          state: 'active',
          at: '2026-10-27T00:00:00Z',
        } as Artifact),
      );

      expect(history.getState()).toBe(before);
      expect(activeTab()).toBe('tab-scratchpad');
      expect(savedWorkspace(thread.id)).toEqual(originalWorkspace);
      expect(savedWorkspace(otherThread.id)).toEqual(otherWorkspace);
      expect(fail).not.toHaveBeenCalled();
    },
  );

  it('opens a current preview and records its document destination', async () => {
    const pending = deferred<FilePreview>();
    vi.mocked(invoke).mockReturnValue(pending.promise);
    const history = createNavigation({ thread: thread.id, document: instructions }, sessionStorage);
    await render(history, [{ ...thread, document: '/repo/result.bin' }]);
    expect(activeTab()).toBe('tab-instructions');
    await act(async () => pending.resolve(preview));
    expect(activeTab()).toBe('tab-file:/repo/result.bin');
    expect(history.getState().current.location.document).toEqual({
      id: 'file:/repo/result.bin',
      kind: 'external',
      path: '/repo/result.bin',
      cwd: '/repo',
      host: null,
      reason: 'binary',
    });
    expect(history.getState().back.map((entry) => entry.location.document)).toEqual([instructions]);
    expect(savedWorkspace().document).toBe('/repo/result.bin');
    expect(fail).not.toHaveBeenCalled();
  });

  it('reports a current preview failure without navigating away from History', async () => {
    const pending = deferred<FilePreview>();
    vi.mocked(invoke).mockReturnValue(pending.promise);
    const history = createNavigation(
      { thread: thread.id, document: instructions, destination: 'history' },
      sessionStorage,
    );
    await render(history, [{ ...thread, document: '/repo/result.bin' }]);
    const destination = history.getState();
    const error = new Error('Preview failed');
    await act(async () => pending.reject(error));
    expect(history.getState()).toBe(destination);
    expect(activeTab()).toBe('tab-instructions');
    expect(savedWorkspace().document).toBe('/repo/result.bin');
    expect(fail).toHaveBeenCalledExactlyOnceWith(error);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('shows nothing for a saved document that no longer exists, without a banner or a write', async () => {
    const pending = deferred<FilePreview>();
    vi.mocked(invoke).mockReturnValue(pending.promise);
    const history = createNavigation({ thread: thread.id, document: instructions }, sessionStorage);
    await render(history, [{ ...thread, document: 'a57482e8-gone.md' }]);
    await act(async () =>
      pending.reject(new Error('[missing] opening document /repo/a57482e8-gone.md: no such file')),
    );
    expect(activeTab()).toBe('tab-instructions');
    expect(fail).not.toHaveBeenCalled();
    expect(invoke).toHaveBeenCalledExactlyOnceWith('preview_document', expect.anything());
  });

  it.each<{ document: string; tab: RegExp }>([
    { document: 'instructions', tab: /^instructions$/ },
    { document: 'artifact:plan-a', tab: /^plan:plan-a$/ },
    { document: '/repo/result.bin', tab: /^file:.*result\.bin$/ },
  ])(
    'brings up $document, opened while its thread was off screen, without showing the pane; asked for on screen, showing it',
    async ({ document, tab }) => {
      vi.mocked(invoke).mockResolvedValue(preview);
      const history = createNavigation({ thread: otherThread.id }, sessionStorage);
      await render(history, [{ ...thread, document }, otherThread]);
      const told: (NavigateOptions | undefined)[] = [];
      history.subscribe((options) => told.push(options));
      // The move itself, then the document the thread brings up as it opens: quietly.
      await act(async () => history.navigate({ thread: thread.id }));
      await vi.waitFor(() => expect(history.getState().current.location.document?.id).toMatch(tab));
      expect(told).toHaveLength(2);
      expect(told[1]?.quiet).toBe(true);

      // Asked for again while the thread shows (`ui open_document`): that one shows the pane.
      await act(async () =>
        history.navigate({ ...history.getState().current.location, destination: 'history' }),
      );
      // The pane's listener: the one the thread's pane put up as it opened.
      const onOpen = vi
        .mocked(listen)
        .mock.calls.filter(([name]) => name === 'river-pilot-open-document')
        .at(-1)![1];
      await act(async () =>
        onOpen({ event: 'river-pilot-open-document', id: 1, payload: thread.id }),
      );
      await vi.waitFor(() =>
        expect(history.getState().current.location.destination).toBeUndefined(),
      );
      expect(history.getState().current.location.document?.id).toMatch(tab);
      expect(told.at(-1)?.quiet).toBe(false);
      expect(fail).not.toHaveBeenCalled();
    },
  );

  it('restores an absent document across thread remounts without activating the latest saved tab', async () => {
    const history = createNavigation({ thread: thread.id }, sessionStorage);
    await render(history);
    expect(activeTab()).toBeUndefined();
    await act(async () => history.navigate({ thread: otherThread.id }));
    await act(async () => history.navigate({ thread: thread.id, document: instructions }));
    expect(activeTab()).toBe('tab-instructions');
    expect(savedWorkspace().active).toBe('instructions');
    await act(async () => history.go('back'));
    expect(history.getState().current.location.thread).toBe(otherThread.id);
    expect(savedWorkspace().active).toBe('instructions');
    await act(async () => history.go('back'));
    expect(history.getState().current.location).toEqual({ thread: thread.id });
    expect(activeTab()).toBeUndefined();
    expect(container.querySelector('.workspace-panel:not([hidden])')).toBeNull();
    expect(savedWorkspace()).toEqual({ tabs: [instructions], active: '', document: '' });
    expect(history.getState().back).toHaveLength(0);
    expect(history.getState().forward).toHaveLength(2);
    await act(async () => history.go('forward'));
    await act(async () => history.go('forward'));
    expect(activeTab()).toBe('tab-instructions');
    expect(invoke).not.toHaveBeenCalled();
  });

  it("opens the sidebar's Pull requests page for a request for a thread's PRs", async () => {
    const history = createNavigation({ thread: thread.id }, sessionStorage);
    await render(history, [{ ...thread, document: 'prs' }, otherThread]);
    expect(history.getState().current.location).toMatchObject({
      thread: thread.id,
      destination: 'prs',
    });
    expect(savedWorkspace().document).toBe('prs');
    expect(fail).not.toHaveBeenCalled();
  });

  it('replaces initial built-in document focus without changing back or forward entries', async () => {
    const history = createNavigation({ thread: otherThread.id }, sessionStorage);
    history.navigate({ thread: thread.id });
    history.navigate({ thread: otherThread.id, document: scratchpad });
    history.go('back');
    const before = history.getState();
    await render(history, [{ ...thread, document: 'instructions' }, otherThread]);
    expect(history.getState().current.location.document).toEqual(instructions);
    expect(history.getState().back).toBe(before.back);
    expect(history.getState().forward).toBe(before.forward);
    expect(activeTab()).toBe('tab-instructions');
    expect(savedWorkspace().document).toBe('instructions');
    expect(invoke).not.toHaveBeenCalled();
    expect(fail).not.toHaveBeenCalled();
  });
});

describe('status board stays on the thread that opened it', () => {
  const needs: WorkspaceTab = { id: 'needs', kind: 'needs' };
  const chief: Thread = {
    ...thread,
    id: 'cos',
    title: 'Chief of Staff',
    delegate: true,
    document: 'status',
  };
  const tabIds = () => [...container.querySelectorAll('[role="tab"]')].map((tab) => tab.id);

  it("shows the status board only on the Chief of Staff and keeps each thread's own tabs", async () => {
    localStorage.setItem(GLOBAL_VIEWS_CLEARED_KEY, JSON.stringify(['']));
    const history = createNavigation({ thread: chief.id }, sessionStorage);
    await render(history, [chief, thread, otherThread]);
    expect(activeTab()).toBe('tab-needs');
    const select = (id: string) => act(async () => history.navigate(savedThreadLocation(id)));

    await select(thread.id);
    expect(tabIds()).toEqual([]);
    await act(async () => history.navigate({ thread: thread.id, document: instructions }));
    await select(otherThread.id);
    expect(tabIds()).toEqual([]);
    await act(async () => history.navigate({ thread: otherThread.id, document: scratchpad }));

    for (let round = 0; round < 2; round++) {
      await select(chief.id);
      expect(tabIds()).toEqual(['tab-needs']);
      expect(activeTab()).toBe('tab-needs');
      await select(thread.id);
      expect(tabIds()).toEqual(['tab-instructions']);
      expect(activeTab()).toBe('tab-instructions');
      await select(otherThread.id);
      expect(tabIds()).toEqual(['tab-scratchpad']);
      expect(activeTab()).toBe('tab-scratchpad');
    }
    expect(savedWorkspace(thread.id).tabs).toEqual([instructions]);
    expect(savedWorkspace(otherThread.id).tabs).toEqual([scratchpad]);
    expect(fail).not.toHaveBeenCalled();
  });

  it("opens a card's file from its declaring thread's host, and links inside it there, with no thread selected", async () => {
    setHostsForTest({ self: { id: 'mac', name: 'mac' } });
    const declarer: Thread = { ...thread, id: 'remote', cwd: '/home/me/repo', host: 'vm' };
    vi.mocked(invoke).mockImplementation(async (_command, args) => ({
      kind: 'text',
      document: { path: (args as { path: string }).path, content: '', hash: '' },
    }));
    const history = createNavigation({ document: { id: 'needs', kind: 'needs' } }, sessionStorage);
    await render(history, [declarer]);
    await act(async () => shown.board!.filesOf(declarer.id).openDocument('docs/notes.md'));
    expect(invoke).toHaveBeenLastCalledWith('preview_document', {
      path: 'docs/notes.md',
      cwd: '/home/me/repo',
      host: 'vm',
    });
    await vi.waitFor(() => expect(shown.editor).toBeDefined());
    await act(async () => shown.editor!.openDocument('docs/next.md'));
    expect(invoke).toHaveBeenLastCalledWith('preview_document', {
      path: 'docs/next.md',
      cwd: '/home/me/repo',
      host: 'vm',
    });
    expect(fail).not.toHaveBeenCalled();
  });

  it.each([
    {
      machine: 'this machine',
      host: null,
      args: { path: '/Users/me/notes/a.md', cwd: '/Users/me/notes' },
    },
    {
      machine: 'a linked host',
      host: 'box',
      args: { path: '/Users/me/notes/a.md', cwd: '/Users/me/notes', host: 'box' },
    },
  ])(
    'opens a file a chat link found on $machine from its own path, not the thread workspace',
    async ({ host, args }) => {
      setHostsForTest({ self: { id: 'mac', name: 'mac' } });
      const remote: Thread = { ...thread, cwd: '/home/me/repo', host: 'vm' };
      vi.mocked(invoke).mockImplementation(async (_command, args) => ({
        kind: 'text',
        document: { path: (args as { path: string }).path, content: '', hash: '' },
      }));
      const history = createNavigation({ thread: remote.id }, sessionStorage);
      await render(history, [remote]);
      await act(async () =>
        window.dispatchEvent(
          new CustomEvent(OPEN_MACHINE_FILE, {
            detail: {
              path: '/Users/me/notes/a.md',
              host,
              location: { line: 3, column: 1 },
            } satisfies MachineFileRequest,
          }),
        ),
      );
      expect(invoke).toHaveBeenCalledExactlyOnceWith('preview_document', args);
      const opened = savedWorkspace(remote.id).tabs.find((tab) => tab.kind === 'file');
      expect(opened).toMatchObject({ path: '/Users/me/notes/a.md', host });
      await vi.waitFor(() => expect(shown.editor?.location).toMatchObject({ line: 3 }));
      expect(fail).not.toHaveBeenCalled();
    },
  );

  it("reports a chat link's file that does not open to the thread whose link asked", async () => {
    setHostsForTest({ self: { id: 'mac', name: 'mac' } });
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === 'preview_document')
        throw 'opening document /Users/me/a.md: permission denied';
      return { sent: true };
    });
    const history = createNavigation({ thread: thread.id }, sessionStorage);
    await render(history);
    await act(async () =>
      window.dispatchEvent(
        new CustomEvent(OPEN_MACHINE_FILE, {
          detail: {
            path: '/Users/me/a.md',
            host: null,
            threadId: otherThread.id,
          } satisfies MachineFileRequest,
        }),
      ),
    );
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('act', {
        action: {
          action: 'report_error',
          id: otherThread.id,
          error: expect.stringContaining('permission denied'),
        },
      }),
    );
    expect(fail).not.toHaveBeenCalled();
  });

  it('opens no plan tab when the plan index refreshes with plans other threads created', async () => {
    localStorage.setItem(GLOBAL_VIEWS_CLEARED_KEY, JSON.stringify(['']));
    const plan = (id: string, owner: string): Artifact =>
      ({
        id,
        kind: 'plan',
        threadId: owner,
        title: id,
        revision: 1,
        state: 'active',
      }) as Artifact;
    const history = createNavigation({ thread: chief.id }, sessionStorage);
    planIndex.index = { plans: [plan('old', thread.id)], threads: [], warps: [] };
    await render(history, [chief, thread, otherThread]);
    expect(tabIds()).toEqual(['tab-needs']);
    for (const id of ['first', 'second', 'third']) {
      planIndex.index = {
        plans: [...(planIndex.index as { plans: Artifact[] }).plans, plan(id, otherThread.id)],
        threads: [],
        warps: [],
      };
      await render(history, [chief, thread, otherThread]);
    }
    expect(tabIds()).toEqual(['tab-needs']);
    expect(activeTab()).toBe('tab-needs');
    expect(planIndex.enabled.every((enabled) => !enabled)).toBe(true);
  });

  it('clears leaked global views once per host, only on its threads not acting for the user', () => {
    const daily: WorkspaceTab = { id: 'daily', kind: 'daily' };
    const save = (id: string, workspace: WorkspaceState) =>
      localStorage.setItem(`river-pilot-workspace-${id}`, JSON.stringify(workspace));
    save(chief.id, { tabs: [needs, daily], active: 'needs', document: 'status' });
    save(thread.id, { tabs: [instructions, needs], active: 'needs', document: '' });
    save(otherThread.id, { tabs: [daily, scratchpad], active: 'scratchpad', document: '' });
    save('remote', { tabs: [needs], active: 'needs', document: '' });
    const local = [chief, thread, otherThread];

    expect(clearLeakedGlobalViews('', local)).toBe(true);
    expect(savedWorkspace(chief.id).tabs).toEqual([needs, daily]);
    expect(savedWorkspace(thread.id)).toEqual({ tabs: [instructions], active: '', document: '' });
    expect(savedWorkspace(otherThread.id)).toEqual({
      tabs: [scratchpad],
      active: 'scratchpad',
      document: '',
    });
    expect(savedWorkspace('remote').tabs).toEqual([needs]);

    save(thread.id, { tabs: [needs], active: 'needs', document: '' });
    expect(clearLeakedGlobalViews('', local)).toBe(false);
    expect(savedWorkspace(thread.id).tabs).toEqual([needs]);

    expect(clearLeakedGlobalViews('devbox', [{ ...thread, id: 'remote' }])).toBe(true);
    expect(savedWorkspace('remote').tabs).toEqual([]);
    expect(savedWorkspace(thread.id).tabs).toEqual([needs]);
    expect(clearLeakedGlobalViews('devbox', [{ ...thread, id: 'remote' }])).toBe(false);
  });

  it('reveals immediately without flashing the empty-tab screen and shows delayed loading feedback while a file link loads', async () => {
    vi.useFakeTimers();
    try {
      setHostsForTest({ self: { id: 'mac', name: 'mac' } });
      const pending = deferred<FilePreview>();
      const reveal = vi.fn();
      vi.mocked(invoke).mockImplementation(() => pending.promise);
      const history = createNavigation({ thread: thread.id }, sessionStorage);
      await render(history, [thread, otherThread], reveal);
      expect(container.querySelector('.workspace-empty')).not.toBeNull();

      await act(async () => {
        window.dispatchEvent(
          new CustomEvent(OPEN_MACHINE_FILE, {
            detail: { path: '/repo/notes.md', host: null } satisfies MachineFileRequest,
          }),
        );
        await Promise.resolve();
      });

      expect(reveal).toHaveBeenCalledOnce();
      expect(container.querySelector('.workspace-empty')).toBeNull();
      // Fast opens (<250ms) do not flash the loading indicator.
      expect(container.querySelector('.file-opening')).toBeNull();

      await act(async () => {
        await vi.advanceTimersByTimeAsync(250);
      });
      expect(container.querySelector('.file-opening')?.textContent).toBe('Opening file…');

      await act(async () => {
        pending.resolve({
          kind: 'text',
          document: { path: '/repo/notes.md', content: '# Notes', hash: 'h' },
        });
        await pending.promise;
      });

      expect(reveal).toHaveBeenCalledOnce();
      expect(container.querySelector('.workspace-empty')).toBeNull();
      expect(container.querySelector('.file-opening')).toBeNull();
      expect(activeTab()).toBe('tab-file:/repo/notes.md');
      expect(fail).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });
});
