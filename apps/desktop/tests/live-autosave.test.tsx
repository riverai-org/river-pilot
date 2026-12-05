// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EditorView } from '@codemirror/view';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act as workflowAct, workflow } from '../src/api';
import { autosaveDelay } from '../src/DocumentView';
import type { EditorCommands } from '../src/editorCommands';
import FileEditor from '../src/FileEditor';
import { flushPlanDraft } from '../src/planDrafts';
import { PlanPane } from '../src/PlanPane';
import { fileDraftKey } from '../src/session';
import { Scratchpad, ThreadInstructions } from '../src/ThreadInstructions';
import type { Artifact, Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return { workflow: vi.fn(), act: vi.fn(), saveThread: vi.fn(), isLinkError, LinkError };
});
const editor = vi.hoisted(() => ({
  props: undefined as
    | { initialValue: string; live?: boolean; placeholder?: string; onChange(text: string): void }
    | undefined,
}));
vi.mock('../src/PlanEditor', () => ({
  default: (props: NonNullable<typeof editor.props>) => {
    editor.props = props;
    return <div className="plan-editor-stub" />;
  },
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
  scratchpad: 'Old notes',
  scratchpadRevision: 3,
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
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  Object.defineProperty(Range.prototype, 'getClientRects', {
    configurable: true,
    value: () => [],
  });
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  localStorage.clear();
  editor.props = undefined;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  document.body.replaceChildren();
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.useRealTimers();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const pause = () => act(async () => vi.advanceTimersByTime(autosaveDelay));
const button = (scope: ParentNode, label: string) =>
  [...scope.querySelectorAll('button')].find((item) => item.textContent === label);

it('autosaves a plan in live preview, shows it like the preview, and saves on leaving', async () => {
  const plan: Artifact = {
    id: 'p1',
    threadId: 'owner',
    kind: 'plan',
    title: 'Ship the fix',
    summary: 'Fix the scheduler',
    text: '# Ship the fix',
    revision: 1,
    at: '2026-11-02T23:00:00Z',
    todos: [{ id: 't1', content: 'Write the test', status: 'pending' }],
  };
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    const draft = input as { revision: number; plan: string };
    return operation === 'update_plan'
      ? { ...plan, revision: draft.revision + 1, text: draft.plan }
      : undefined;
  });
  localStorage.setItem('river-pilot-plan-draft-owner-p1-view', 'live');
  const actions = document.createElement('div');
  document.body.append(actions);
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        plan={plan}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={createRef<EditorCommands>()}
        viewActions={actions}
        changed={() => {}}
      />,
    ),
  );
  const live = container.querySelector('.plan-live')!;
  expect(live.querySelector('.plan-overview')?.textContent).toBe('Fix the scheduler');
  expect(live.querySelector('.plan-tasks')?.textContent).toContain('Write the test');
  expect(editor.props?.live).toBe(true);

  await act(async () => editor.props!.onChange('# Ship the fix today'));
  expect(workflow).not.toHaveBeenCalled();
  await pause();
  expect(workflow).toHaveBeenCalledExactlyOnceWith(
    'owner',
    'update_plan',
    expect.objectContaining({ id: 'p1', revision: 1, plan: '# Ship the fix today' }),
  );

  await act(async () => editor.props!.onChange('# Ship it now'));
  await act(async () => button(actions, 'Preview')!.click());
  await act(async () => vi.advanceTimersByTime(0));
  expect(workflow).toHaveBeenLastCalledWith(
    'owner',
    'update_plan',
    expect.objectContaining({ revision: 2, plan: '# Ship it now' }),
  );
});

it('autosaves a Markdown file in live preview inside the file preview container', async () => {
  const written: string[] = [];
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const content = (args as { content?: string } | undefined)?.content;
    if (command === 'watch_document') return { path: 'notes.md', content: '# Notes\n', hash: 'h1' };
    if (command === 'write_document') {
      written.push(content!);
      return { status: 'saved', document: { path: 'notes.md', content, hash: 'h2' } };
    }
    if (command === 'read_document')
      return { path: 'notes.md', content: written.at(-1) ?? '# Notes\n', hash: 'h2' };
  });
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/repo', 'notes.md', null)}`, 'live');
  await act(async () =>
    root.render(
      <FileEditor
        path="notes.md"
        cwd="/repo"
        host={null}
        active
        dirtyChanged={() => {}}
        commands={createRef<EditorCommands>()}
        renamed={() => {}}
        viewActions={null}
        openDocument={() => {}}
      />,
    ),
  );
  const host = container.querySelector('.code-editor-live')!;
  expect(host.classList).toContain('document-body');
  const view = EditorView.findFromDOM(host.querySelector('.cm-editor') as HTMLElement)!;
  expect(view.dom.classList).toContain('cm-live-preview');

  await act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: 'Hi' } }));
  expect(written).toEqual([]);
  await pause();
  expect(written).toEqual(['# Notes\nHi']);
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => (resolve = done));
  return { promise, resolve };
}

const plan: Artifact = {
  id: 'p1',
  threadId: 'owner',
  kind: 'plan',
  title: 'Ship the fix',
  summary: '',
  text: '# Ship the fix',
  revision: 1,
  at: '2026-11-02T23:00:00Z',
};

function renderPlan(actions: HTMLDivElement | null = null) {
  localStorage.setItem('river-pilot-plan-draft-owner-p1-view', 'live');
  return act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        plan={plan}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={createRef<EditorCommands>()}
        viewActions={actions}
        changed={() => {}}
      />,
    ),
  );
}

const updates = () =>
  vi
    .mocked(workflow)
    .mock.calls.filter(([, operation]) => operation === 'update_plan')
    .map(([, , input]) => input as { revision: number; plan: string });

it('saves edits made during a plan save after leaving live preview', async () => {
  const first = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    return draft.revision === 1 ? first.promise : { ...plan, revision: 3, text: draft.plan };
  });
  const actions = document.createElement('div');
  document.body.append(actions);
  await renderPlan(actions);
  await act(async () => editor.props!.onChange('# First'));
  await pause();
  await act(async () => editor.props!.onChange('# Second'));
  await act(async () => button(actions, 'Preview')!.click());
  expect(updates()).toHaveLength(1);
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# First' }));
  await act(async () => vi.advanceTimersByTime(0));
  expect(updates()).toEqual([
    expect.objectContaining({ revision: 1, plan: '# First' }),
    expect.objectContaining({ revision: 2, plan: '# Second' }),
  ]);
});

it('saves a pending live plan edit when the plan closes', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) =>
    operation === 'update_plan'
      ? { ...plan, revision: 2, text: (input as Artifact).text }
      : undefined,
  );
  await renderPlan();
  await act(async () => editor.props!.onChange('# Closing'));
  await act(async () => root.render(<></>));
  expect(updates()).toEqual([]);
  await pause();
  expect(updates()).toEqual([expect.objectContaining({ revision: 1, plan: '# Closing' })]);
});

it('saves edits made during a file save after leaving live preview', async () => {
  const written: string[] = [];
  const first = deferred<void>();
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const content = (args as { content?: string } | undefined)?.content;
    if (command === 'watch_document') return { path: 'notes.md', content: '# Notes\n', hash: 'h1' };
    if (command === 'write_document') {
      written.push(content!);
      if (written.length === 1) await first.promise;
      return {
        status: 'saved',
        document: { path: 'notes.md', content, hash: `h${written.length + 1}` },
      };
    }
    if (command === 'read_document')
      return { path: 'notes.md', content: written.at(-1), hash: `h${written.length + 1}` };
  });
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/repo', 'notes.md', null)}`, 'live');
  const commands = createRef<EditorCommands>();
  await act(async () =>
    root.render(
      <FileEditor
        path="notes.md"
        cwd="/repo"
        host={null}
        active
        dirtyChanged={() => {}}
        commands={commands}
        renamed={() => {}}
        viewActions={null}
        openDocument={() => {}}
      />,
    ),
  );
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  const type = (text: string) =>
    act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: text } }));
  await type('A');
  await pause();
  await type('B');
  await act(async () => commands.current!.actions.find((a) => a.label === 'Open preview')!.run());
  expect(written).toEqual(['# Notes\nA']);
  await act(async () => first.resolve());
  await act(async () => vi.advanceTimersByTime(0));
  expect(written).toEqual(['# Notes\nA', '# Notes\nAB']);
});

/**
 * A scratchpad on the daemon: a save names the revision it replaces, and a
 * stale one is refused, as `set_scratchpad` does. A save waits for `hold`.
 */
function scratchpadServer() {
  // Each test's scratchpad is its own document, apart from any save another left running.
  const id = crypto.randomUUID();
  const server = {
    id,
    text: 'Old notes',
    revision: 3,
    saves: [] as { text: string; revision: number }[],
    hold: undefined as Promise<void> | undefined,
    /** Fails the next save without reaching the scratchpad, as a dropped request does. */
    failNext: false,
    /** An agent's save, outside the view. */
    write(text: string) {
      server.text = text;
      server.revision++;
    },
  };
  vi.mocked(workflowAct).mockImplementation(async (action) => {
    const { text, revision } = action as { text: string; revision: number };
    server.saves.push({ text, revision });
    await server.hold;
    if (server.failNext) {
      server.failNext = false;
      throw new Error('Connection lost');
    }
    if (revision !== server.revision)
      throw new Error(`Scratchpad changed: it is at revision ${server.revision}, not ${revision}`);
    server.write(text);
    return { ...thread, id, scratchpad: text, scratchpadRevision: server.revision };
  });
  return server;
}

type Server = ReturnType<typeof scratchpadServer>;
const scratchpad = (server: Server) => (
  <Scratchpad
    thread={{
      ...thread,
      id: server.id,
      scratchpad: server.text,
      scratchpadRevision: server.revision,
    }}
    openDocument={() => {}}
  />
);
/** Renders the scratchpad as the thread now reports it. */
const report = (server: Server) => act(async () => root.render(scratchpad(server)));
const openLive = async (server: Server) => {
  await report(server);
  await act(async () => button(container, 'Live')!.click());
};
const type = (text: string) => act(async () => editor.props!.onChange(text));

it('autosaves the scratchpad in live preview without Save or Cancel buttons', async () => {
  const server = scratchpadServer();
  await openLive(server);
  expect(editor.props).toMatchObject({
    initialValue: 'Old notes',
    live: true,
    placeholder: 'Nothing on the scratchpad yet.',
  });
  expect(button(container, 'Cancel')).toBeUndefined();
  expect(button(container, 'Save scratchpad')).toBeUndefined();

  await type('New notes');
  expect(server.saves).toEqual([]);
  await pause();
  expect(server.saves).toEqual([{ text: 'New notes', revision: 3 }]);

  // The next save names the revision the last one returned, before the thread reports it.
  await type('Newer notes');
  await pause();
  expect(server.saves.at(-1)).toEqual({ text: 'Newer notes', revision: 4 });
  expect(server.text).toBe('Newer notes');
  expect(editor.props!.initialValue).toBe('Newer notes');
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await report(server);
  expect(container.querySelector('[role="alert"]')).toBeNull();
});

it('follows agent edits in live preview and keeps unsaved edits that conflict', async () => {
  const server = scratchpadServer();
  await openLive(server);
  server.write('Agent notes');
  await report(server);
  expect(editor.props!.initialValue).toBe('Agent notes');
  expect(container.querySelector('[role="alert"]')).toBeNull();

  await type('Mine');
  server.write('Agent again');
  await report(server);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  await pause();
  expect(server.text).toBe('Agent again');
  expect(editor.props!.initialValue).toBe('Mine');
});

it('saves the last scratchpad edit at once on leaving live preview, after the save in flight', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await type('Newer notes');
  await act(async () => button(container, 'Preview')!.click());
  expect(server.saves).toEqual([{ text: 'New notes', revision: 3 }]);
  expect(container.querySelector('.instruction-preview')?.textContent).toContain('Newer notes');
  await act(async () => hold.resolve());
  expect(server.saves.at(-1)).toEqual({ text: 'Newer notes', revision: 4 });
  expect(server.text).toBe('Newer notes');
});

it('follows the thread once it shows a live save, including a later return to older text', async () => {
  const server = scratchpadServer();
  await openLive(server);
  await type('New notes');
  await pause();
  await report(server);
  server.write('Agent notes');
  await report(server);
  server.write('Old notes');
  await report(server);
  expect(editor.props!.initialValue).toBe('Old notes');
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await type('Mine');
  await pause();
  expect(server.saves.at(-1)).toEqual({ text: 'Mine', revision: 6 });
  expect(server.text).toBe('Mine');
});

it('keeps a revert typed during a scratchpad save that ends after the view closes, then saves it', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await type('Old notes');
  await act(async () => root.render(<></>));
  await act(async () => hold.resolve());
  expect(
    JSON.parse(localStorage.getItem(`river-pilot-scratchpad-draft-${server.id}`)!),
  ).toMatchObject({
    previous: 'New notes',
    text: 'Old notes',
  });
  await report(server);
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Unsaved draft');
  expect(preview.textContent).toContain('Old notes');

  // The save the revert scheduled still runs.
  await pause();
  expect(server.saves.at(-1)).toEqual({ text: 'Old notes', revision: 4 });
  await report(server);
  expect(preview.textContent).not.toContain('Unsaved draft');
  expect(preview.textContent).toContain('Old notes');
});

it('queues a reopened scratchpad behind the save its earlier view started', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await act(async () => root.render(<></>));
  await openLive(server);
  expect(editor.props!.initialValue).toBe('New notes');
  await type('Newer notes');
  await pause();
  expect(server.saves).toEqual([{ text: 'New notes', revision: 3 }]);
  await act(async () => hold.resolve());
  expect(server.saves).toEqual([
    { text: 'New notes', revision: 3 },
    { text: 'Newer notes', revision: 4 },
  ]);
  await report(server);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(editor.props!.initialValue).toBe('Newer notes');
});

it('saves from Editor over the revision a live save returned, before the thread reports it', async () => {
  const server = scratchpadServer();
  await openLive(server);
  await type('New notes');
  await pause();
  await act(async () => button(container, 'Editor')!.click());
  const textarea = container.querySelector('textarea')!;
  expect(textarea.value).toBe('New notes');
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      textarea,
      'Edited notes',
    );
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => button(container, 'Save scratchpad')!.click());
  expect(server.saves.at(-1)).toEqual({ text: 'Edited notes', revision: 4 });
  expect(server.text).toBe('Edited notes');
});

it('keeps a plan revert typed during a save, then saves it', async () => {
  const first = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    return draft.revision === 1
      ? first.promise
      : { ...plan, revision: draft.revision + 1, text: draft.plan };
  });
  await renderPlan();
  await act(async () => editor.props!.onChange('# Changed'));
  await pause();
  await act(async () => editor.props!.onChange('# Ship the fix'));
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# Changed' }));
  expect(editor.props!.initialValue).toBe('# Ship the fix');
  await pause();
  expect(updates().at(-1)).toEqual(
    expect.objectContaining({ revision: 2, plan: '# Ship the fix' }),
  );
});

it('saves only the live text on leaving live preview; later Editor edits stay unsaved', async () => {
  const first = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    return draft.revision === 1
      ? first.promise
      : { ...plan, revision: draft.revision + 1, text: draft.plan };
  });
  const actions = document.createElement('div');
  document.body.append(actions);
  await renderPlan(actions);
  await act(async () => editor.props!.onChange('# B'));
  await pause();
  await act(async () => editor.props!.onChange('# C'));
  await act(async () => button(actions, 'Editor')!.click());
  await act(async () => editor.props!.onChange('# D'));
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# B' }));
  expect(updates()).toEqual([
    expect.objectContaining({ revision: 1, plan: '# B' }),
    expect.objectContaining({ revision: 2, plan: '# C' }),
  ]);
  expect(JSON.parse(localStorage.getItem('river-pilot-plan-draft-owner-p1')!)).toMatchObject({
    plan: '# D',
    revision: 3,
  });
});

it('gives a plan reopened during a save the revision that save returned', async () => {
  const first = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    return draft.revision === 1
      ? first.promise
      : { ...plan, revision: draft.revision + 1, text: draft.plan };
  });
  await renderPlan();
  await act(async () => editor.props!.onChange('# B'));
  await pause();
  await act(async () => root.render(<></>));
  await renderPlan();
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# B' }));
  expect(editor.props!.initialValue).toBe('# B');
  await act(async () => editor.props!.onChange('# C'));
  await pause();
  expect(updates().at(-1)).toEqual(expect.objectContaining({ revision: 2, plan: '# C' }));
  expect(container.querySelector('.plan-conflict')).toBeNull();
});

it('offers live preview for a plan only once it is saved', async () => {
  const actions = document.createElement('div');
  document.body.append(actions);
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={createRef<EditorCommands>()}
        viewActions={actions}
        changed={() => {}}
      />,
    ),
  );
  expect(button(actions, 'Editor')).toBeDefined();
  expect(button(actions, 'Live')).toBeUndefined();
});

/** A file on disk: a write names the hash it replaces, and a stale one is refused. */
function fileServer() {
  const path = `${crypto.randomUUID()}.md`;
  const disk = { path, content: '# Notes\n', hash: 'h1' };
  const server = {
    path,
    disk,
    calls: [] as { command: string; content?: string; hash?: string }[],
    hold: undefined as Promise<void> | undefined,
    /** Holds `read_document`, the read after a save. */
    readHold: undefined as Promise<void> | undefined,
    token: '',
    notify: undefined as ((event: { payload: unknown }) => void) | undefined,
    /** The watcher's report of the file on disk. */
    changed() {
      server.notify?.({ payload: { token: server.token, document: { ...disk } } });
    },
  };
  vi.mocked(listen).mockImplementation(async (_event, handler) => {
    server.notify = handler as typeof server.notify;
    return () => {};
  });
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const { content, hash, token } = (args ?? {}) as {
      content?: string;
      hash?: string;
      token?: string;
    };
    server.calls.push({ command, content, hash });
    if (command === 'watch_document') {
      server.token = token!;
      return { ...disk };
    }
    if (command === 'read_document') {
      await server.readHold;
      return { ...disk };
    }
    if (command === 'write_document') {
      await server.hold;
      if (hash !== disk.hash) return { status: 'conflict', document: { ...disk } };
      disk.content = content!;
      disk.hash = `h${Number(disk.hash.slice(1)) + 1}`;
      return { status: 'saved', document: { ...disk } };
    }
    if (command === 'rename_document') return { ...disk, path: 'renamed.md' };
  });
  return server;
}

async function renderFile(server: ReturnType<typeof fileServer>) {
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/repo', server.path, null)}`, 'live');
  const commands = createRef<EditorCommands>();
  await act(async () =>
    root.render(
      <FileEditor
        path={server.path}
        cwd="/repo"
        host={null}
        active
        dirtyChanged={() => {}}
        commands={commands}
        renamed={() => {}}
        viewActions={null}
        openDocument={() => {}}
      />,
    ),
  );
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  const type = (text: string) =>
    act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: text } }));
  return { commands, type };
}

const writes = (server: ReturnType<typeof fileServer>) =>
  server.calls.filter((call) => call.command === 'write_document');

it('gives a file reopened during a save the version that save wrote', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const first = await renderFile(server);
  await first.type('A');
  await pause();
  await act(async () => root.render(<></>));
  const reopened = await renderFile(server);
  await act(async () => hold.resolve());
  await reopened.type('B');
  await pause();
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nA', 'h1'],
    ['# Notes\nAB', 'h2'],
  ]);
  expect(server.disk.content).toBe('# Notes\nAB');
  expect(container.querySelector('.file-conflict')).toBeNull();
});

it('writes a scheduled live save before renaming the file', async () => {
  const server = fileServer();
  const { commands, type } = await renderFile(server);
  await type('A');
  await act(async () => commands.current!.rename('renamed.md'));
  const order = server.calls
    .map((call) => call.command)
    .filter((command) => command === 'write_document' || command === 'rename_document');
  expect(order).toEqual(['write_document', 'rename_document']);
  expect(server.disk.content).toBe('# Notes\nA');
});

it('opens Editor on the text a live scratchpad save is sending', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('textarea')!.value).toBe('New notes');
  await act(async () => hold.resolve());
  expect(server.text).toBe('New notes');
  expect(container.querySelector('textarea')!.value).toBe('New notes');
});

it('keeps the text of a live scratchpad save that fails after switching to Editor', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await act(async () => button(container, 'Editor')!.click());
  server.write('Agent notes');
  await act(async () => hold.resolve());
  expect(server.text).toBe('Agent notes');
  expect(container.querySelector('textarea')!.value).toBe('New notes');
  expect(
    JSON.parse(localStorage.getItem(`river-pilot-scratchpad-draft-${server.id}`)!),
  ).toMatchObject({
    text: 'New notes',
  });
});

it('saves a scratchpad draft stored before revisions over the current revision', async () => {
  const server = scratchpadServer();
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${server.id}`,
    JSON.stringify({ previous: 'Old notes', text: 'Recovered notes' }),
  );
  await report(server);
  expect(container.querySelector('.instruction-preview')?.textContent).toContain('Unsaved draft');
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('textarea')!.value).toBe('Recovered notes');
  await act(async () => button(container, 'Save scratchpad')!.click());
  expect(server.saves).toEqual([{ text: 'Recovered notes', revision: 3 }]);
  expect(server.text).toBe('Recovered notes');
});

it('keeps a scratchpad draft stored before revisions as a conflict once the scratchpad moved on', async () => {
  const server = scratchpadServer();
  server.write('Agent notes');
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${server.id}`,
    JSON.stringify({ previous: 'Old notes', text: 'Recovered notes' }),
  );
  await report(server);
  await act(async () => button(container, 'Live')!.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  await type('Recovered notes, edited');
  await pause();
  expect(server.saves).toEqual([]);
  expect(server.text).toBe('Agent notes');
});

it('stores that the thread reported an instructions save, so reopening shows a later restore', async () => {
  const id = crypto.randomUUID();
  let saved = 'Alpha';
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'set_thread_instructions') return undefined;
    const { previous, instructions } = input as { previous: string; instructions: string };
    if (previous !== saved) throw new Error('Instructions changed');
    saved = instructions;
    return { ...thread, id, instructions };
  });
  const instructions = () => (
    <ThreadInstructions thread={{ ...thread, id, instructions: saved }} openDocument={() => {}} />
  );
  await act(async () => root.render(instructions()));
  await act(async () => button(container, 'Live')!.click());
  await type('Beta');
  await pause();
  expect(saved).toBe('Beta');
  await act(async () => root.render(instructions()));
  saved = 'Alpha';
  await act(async () => root.render(instructions()));
  expect(editor.props!.initialValue).toBe('Alpha');
  await act(async () => root.render(<></>));
  await act(async () => root.render(instructions()));
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Alpha');
  expect(preview.textContent).not.toContain('Unsaved draft');
});

it('keeps the version a scratchpad draft builds on while its save is in flight', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  server.write('Agent notes');
  await report(server);
  await type('New notes, more');
  await act(async () => hold.resolve());
  await pause();
  expect(server.saves).toEqual([{ text: 'New notes', revision: 3 }]);
  expect(server.text).toBe('Agent notes');
  expect(editor.props!.initialValue).toBe('New notes, more');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
});

it('settles a scratchpad save left in flight when River Pilot closed, from what the thread shows', async () => {
  const landed = scratchpadServer();
  landed.write('New notes');
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${landed.id}`,
    JSON.stringify({ previous: 'Old notes', revision: 3, text: 'New notes', sending: 'New notes' }),
  );
  await report(landed);
  let preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('New notes');
  expect(preview.textContent).not.toContain('Unsaved draft');

  const lost = scratchpadServer();
  lost.write('Agent notes');
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${lost.id}`,
    JSON.stringify({ previous: 'Old notes', revision: 3, text: 'New notes', sending: 'New notes' }),
  );
  await act(async () => root.render(<></>));
  await report(lost);
  preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Unsaved draft');
  await act(async () => button(container, 'Live')!.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  await type('New notes, more');
  await pause();
  expect(lost.saves).toEqual([]);
});

it('takes a newer scratchpad revision whose text the draft still builds on', async () => {
  const server = scratchpadServer();
  await openLive(server);
  await act(async () => button(container, 'Editor')!.click());
  const textarea = container.querySelector('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      textarea,
      'Mine',
    );
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  server.write('Old notes');
  await report(server);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await act(async () => button(container, 'Save scratchpad')!.click());
  expect(server.saves).toEqual([{ text: 'Mine', revision: 4 }]);
  expect(server.text).toBe('Mine');
});

it('saves unsaved Editor edits after entering live preview', async () => {
  const server = scratchpadServer();
  await report(server);
  await act(async () => button(container, 'Editor')!.click());
  const textarea = container.querySelector('textarea')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      textarea,
      'Edited notes',
    );
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => button(container, 'Live')!.click());
  expect(server.saves).toEqual([]);
  await pause();
  expect(server.saves).toEqual([{ text: 'Edited notes', revision: 3 }]);

  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    const draft = input as { revision: number; plan: string };
    return operation === 'update_plan'
      ? { ...plan, revision: draft.revision + 1, text: draft.plan }
      : undefined;
  });
  const actions = document.createElement('div');
  document.body.append(actions);
  await renderPlan(actions);
  await act(async () => button(actions, 'Editor')!.click());
  await act(async () => editor.props!.onChange('# Editor edit'));
  await pause();
  expect(updates()).toEqual([]);
  await act(async () => button(actions, 'Live')!.click());
  await pause();
  expect(updates()).toEqual([expect.objectContaining({ revision: 1, plan: '# Editor edit' })]);
});

it('keeps a queued live plan save when Editor returns to the text being saved', async () => {
  const first = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    return draft.revision === 1
      ? first.promise
      : { ...plan, revision: draft.revision + 1, text: draft.plan };
  });
  const actions = document.createElement('div');
  document.body.append(actions);
  await renderPlan(actions);
  await act(async () => editor.props!.onChange('# B'));
  await pause();
  await act(async () => editor.props!.onChange('# C'));
  await act(async () => button(actions, 'Editor')!.click());
  await act(async () => editor.props!.onChange('# B'));
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# B' }));
  expect(updates()).toEqual([
    expect.objectContaining({ revision: 1, plan: '# B' }),
    expect.objectContaining({ revision: 2, plan: '# C' }),
  ]);
  expect(JSON.parse(localStorage.getItem('river-pilot-plan-draft-owner-p1')!)).toMatchObject({
    plan: '# B',
    revision: 3,
  });
});

it('keeps a queued live file save when Editor returns to the text being saved', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const { commands, type: typeFile } = await renderFile(server);
  await typeFile('A');
  await pause();
  await typeFile('C');
  await act(async () => commands.current!.actions.find((a) => a.label === 'Open editor')!.run());
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  await act(async () =>
    view.dispatch({ changes: { from: view.state.doc.length - 1, to: view.state.doc.length } }),
  );
  await act(async () => hold.resolve());
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nA', 'h1'],
    ['# Notes\nAC', 'h2'],
  ]);
  expect(server.disk.content).toBe('# Notes\nAC');
  expect(view.state.doc.toString()).toBe('# Notes\nA');
});

it('keeps a revert in a scratchpad draft whose save was in flight when River Pilot closed', async () => {
  const server = scratchpadServer();
  server.write('Agent notes');
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${server.id}`,
    JSON.stringify({ previous: 'Old notes', revision: 3, text: 'Old notes', sending: 'New notes' }),
  );
  await report(server);
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Unsaved draft');
  expect(preview.textContent).toContain('Old notes');
  expect(
    JSON.parse(localStorage.getItem(`river-pilot-scratchpad-draft-${server.id}`)!),
  ).toMatchObject({
    text: 'Old notes',
  });
  await act(async () => button(container, 'Live')!.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
});

it('keeps a file draft a queued save needs when the watcher reports the last save', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const { commands, type: typeFile } = await renderFile(server);
  await typeFile('A');
  await pause();
  await typeFile('C');
  await act(async () => commands.current!.actions.find((a) => a.label === 'Open editor')!.run());
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  await act(async () =>
    view.dispatch({ changes: { from: view.state.doc.length - 1, to: view.state.doc.length } }),
  );
  const read = deferred<void>();
  server.readHold = read.promise;
  await act(async () => hold.resolve());
  await act(async () => server.changed());
  await act(async () => read.resolve());
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nA', 'h1'],
    ['# Notes\nAC', 'h2'],
  ]);
  expect(server.disk.content).toBe('# Notes\nAC');
});

it('saves unsaved edits of a file reopened in live preview', async () => {
  const server = fileServer();
  const disk = { ...server.disk };
  localStorage.setItem(
    `river-pilot-file-draft-${fileDraftKey('/repo', server.path, null)}`,
    JSON.stringify({ text: '# Notes\nRecovered', base: disk, disk }),
  );
  await renderFile(server);
  expect(writes(server)).toEqual([]);
  await pause();
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nRecovered', 'h1'],
  ]);
});

it('saves unsaved edits of a plan reopened in live preview', async () => {
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    const draft = input as { revision: number; plan: string };
    return operation === 'update_plan'
      ? { ...plan, revision: draft.revision + 1, text: draft.plan }
      : undefined;
  });
  localStorage.setItem(
    'river-pilot-plan-draft-owner-p1',
    JSON.stringify({ revision: 1, name: plan.title, overview: '', plan: '# Recovered', todos: [] }),
  );
  await renderPlan();
  expect(editor.props!.initialValue).toBe('# Recovered');
  expect(updates()).toEqual([]);
  await pause();
  expect(updates()).toEqual([expect.objectContaining({ revision: 1, plan: '# Recovered' })]);
});

it('drops a scheduled live file save once Overwrite writes the latest text', async () => {
  const server = fileServer();
  const { type: typeFile } = await renderFile(server);
  await typeFile('A');
  server.disk.content = '# Changed elsewhere\n';
  server.disk.hash = 'h9';
  await act(async () => server.changed());
  expect(container.querySelector('.file-conflict')).not.toBeNull();
  await typeFile('B');
  await act(async () => button(container, 'Overwrite')!.click());
  await pause();
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nAB', 'h9'],
  ]);
  expect(server.disk.content).toBe('# Notes\nAB');
});

it('keeps a revert typed during a scratchpad save that another writer made fail', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openLive(server);
  await type('New notes');
  await pause();
  await type('Old notes');
  server.write('Agent notes');
  await act(async () => hold.resolve());
  await report(server);
  expect(server.text).toBe('Agent notes');
  expect(editor.props!.initialValue).toBe('Old notes');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  expect(
    JSON.parse(localStorage.getItem(`river-pilot-scratchpad-draft-${server.id}`)!),
  ).toMatchObject({
    text: 'Old notes',
  });
  // The revert's own save names the stale revision, so it is refused too.
  await pause();
  expect(server.text).toBe('Agent notes');
  expect(editor.props!.initialValue).toBe('Old notes');
});

it('saves a revert typed during a scratchpad save that failed while the scratchpad kept it', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  server.failNext = true;
  await openLive(server);
  await type('New notes');
  await pause();
  await type('Old notes');
  await act(async () => hold.resolve());
  await report(server);
  expect(server.text).toBe('Old notes');
  expect(editor.props!.initialValue).toBe('Old notes');
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  // The revert's own save then goes through: the scratchpad is unchanged.
  await pause();
  expect(server.saves).toEqual([
    { text: 'New notes', revision: 3 },
    { text: 'Old notes', revision: 3 },
  ]);
  await report(server);
  expect(container.querySelector('[role="alert"]')?.textContent ?? '').not.toContain(
    'Saved scratchpad changed',
  );
  expect(editor.props!.initialValue).toBe('Old notes');
});

it('shows instructions an agent restored after a save that ended while they were closed', async () => {
  const id = crypto.randomUUID();
  let saved = 'Alpha';
  const hold = deferred<void>();
  const sent: { previous: string; instructions: string }[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'set_thread_instructions') return undefined;
    const request = input as { previous: string; instructions: string };
    sent.push(request);
    if (sent.length === 1) await hold.promise;
    if (request.previous !== saved) throw new Error('Instructions changed');
    saved = request.instructions;
    return { ...thread, id, instructions: saved };
  });
  const instructions = () => (
    <ThreadInstructions thread={{ ...thread, id, instructions: saved }} openDocument={() => {}} />
  );
  await act(async () => root.render(instructions()));
  await act(async () => button(container, 'Live')!.click());
  await type('Beta');
  await pause();
  await act(async () => root.render(<></>));
  await act(async () => hold.resolve());
  expect(saved).toBe('Beta');
  saved = 'Alpha';
  await act(async () => root.render(instructions()));
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Alpha');
  expect(preview.textContent).not.toContain('Unsaved draft');
  await act(async () => button(container, 'Live')!.click());
  expect(editor.props!.initialValue).toBe('Alpha');
  await type('Gamma');
  await pause();
  expect(sent.at(-1)).toEqual({ previous: 'Alpha', instructions: 'Gamma' });
  expect(saved).toBe('Gamma');
});

it('keeps a plan revert typed during a save that another writer made fail', async () => {
  const server = { revision: 1, text: plan.text };
  const hold = deferred<void>();
  let first = true;
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'update_plan') return undefined;
    const draft = input as { revision: number; plan: string };
    if (first) {
      first = false;
      await hold.promise;
    }
    if (draft.revision !== server.revision)
      throw new Error('This plan changed since you opened it.');
    server.revision++;
    server.text = draft.plan;
    return { ...plan, revision: server.revision, text: server.text };
  });
  await renderPlan();
  await act(async () => editor.props!.onChange('# B'));
  await pause();
  await act(async () => editor.props!.onChange('# Ship the fix'));
  server.revision = 2;
  server.text = '# Agent';
  await act(async () => hold.resolve());
  await pause();
  expect(server.text).toBe('# Agent');
  expect(updates().map((input) => [input.revision, input.plan])).toEqual([
    [1, '# B'],
    [1, '# Ship the fix'],
  ]);
  expect(editor.props!.initialValue).toBe('# Ship the fix');
  expect(JSON.parse(localStorage.getItem('river-pilot-plan-draft-owner-p1')!)).toMatchObject({
    plan: '# Ship the fix',
    revision: 1,
  });
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        plan={{ ...plan, revision: 2, text: '# Agent' }}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={createRef<EditorCommands>()}
        viewActions={null}
        changed={() => {}}
      />,
    ),
  );
  expect(container.querySelector('.plan-conflict')).not.toBeNull();
  expect(editor.props!.initialValue).toBe('# Ship the fix');
});

it('keeps a file revert typed during a save that another writer made fail', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const { type: typeFile } = await renderFile(server);
  await typeFile('B');
  await pause();
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  await act(async () =>
    view.dispatch({ changes: { from: view.state.doc.length - 1, to: view.state.doc.length } }),
  );
  server.disk.content = '# Changed elsewhere\n';
  server.disk.hash = 'h9';
  await act(async () => hold.resolve());
  await pause();
  expect(server.disk.content).toBe('# Changed elsewhere\n');
  expect(view.state.doc.toString()).toBe('# Notes\n');
  expect(container.querySelector('.file-conflict')).not.toBeNull();
  expect(
    JSON.parse(
      localStorage.getItem(`river-pilot-file-draft-${fileDraftKey('/repo', server.path, null)}`)!,
    ),
  ).toMatchObject({ text: '# Notes\n' });
});

it('follows the thread after an instructions save even when the update showing it never arrived', async () => {
  const id = crypto.randomUUID();
  let saved = 'Alpha';
  const sent: { previous: string; instructions: string }[] = [];
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) => {
    if (operation !== 'set_thread_instructions') return undefined;
    const request = input as { previous: string; instructions: string };
    sent.push(request);
    if (request.previous !== saved) throw new Error('Instructions changed');
    saved = request.instructions;
    return { ...thread, id, instructions: saved };
  });
  const before = { ...thread, id, instructions: 'Alpha' };
  const view = (value: Thread) => <ThreadInstructions thread={value} openDocument={() => {}} />;
  await act(async () => root.render(view(before)));
  await act(async () => button(container, 'Live')!.click());
  await type('Beta');
  await pause();
  expect(saved).toBe('Beta');
  // No thread update yet: the view keeps the text it saved.
  await act(async () => root.render(view(before)));
  expect(editor.props!.initialValue).toBe('Beta');
  // The agent restores the old text; the daemon delivers only that newest state.
  saved = 'Alpha';
  await act(async () => root.render(view({ ...thread, id, instructions: 'Alpha' })));
  expect(editor.props!.initialValue).toBe('Alpha');
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await type('Gamma');
  await pause();
  expect(sent.at(-1)).toEqual({ previous: 'Alpha', instructions: 'Gamma' });
  expect(saved).toBe('Gamma');
});

it('does not let an overdue 250 ms plan autosave timer clobber a newer flushed edit', async () => {
  const key = 'river-pilot-plan-draft-owner-new';
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={createRef<EditorCommands>()}
        viewActions={null}
        changed={() => {}}
      />,
    ),
  );
  // Before React flushes passive effects for the edit, the initial mount's
  // 250 ms timer expires right after `flushPlanDraft` writes the edited text.
  let storedAfterTimer: string | null = null;
  await act(async () => {
    editor.props!.onChange('Keep this pending plan content# Plan\n\n');
    flushPlanDraft(key);
    vi.advanceTimersByTime(250);
    storedAfterTimer = localStorage.getItem(key);
  });
  expect(JSON.parse(storedAfterTimer!).plan).toBe('Keep this pending plan content# Plan\n\n');
  expect(JSON.parse(localStorage.getItem(key)!).plan).toBe(
    'Keep this pending plan content# Plan\n\n',
  );
});

it('does not let an overdue 250 ms plan autosave timer resurrect a discarded draft', async () => {
  const key = 'river-pilot-plan-draft-owner-p1';
  localStorage.setItem(`${key}-view`, 'editor');
  const actions = document.createElement('div');
  document.body.append(actions);
  const commands = createRef<EditorCommands>();
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        plan={plan}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={commands}
        viewActions={actions}
        changed={() => {}}
      />,
    ),
  );
  await act(async () => editor.props!.onChange('# Unsaved edit'));
  let storedAfterTimer: string | null = 'not-checked';
  await act(async () => {
    commands.current!.actions.find((action) => action.label === 'Discard changes')!.run();
    vi.advanceTimersByTime(250);
    storedAfterTimer = localStorage.getItem(key);
  });
  expect(storedAfterTimer).toBeNull();
  expect(localStorage.getItem(key)).toBeNull();
});

it('does not let an overdue 250 ms plan autosave timer resurrect a created new-plan draft', async () => {
  const key = 'river-pilot-plan-draft-owner-new';
  const createHold = deferred<Artifact>();
  vi.mocked(workflow).mockImplementation(async (_thread, operation) =>
    operation === 'create_plan' ? createHold.promise : undefined,
  );
  const commands = createRef<EditorCommands>();
  await act(async () =>
    root.render(
      <PlanPane
        thread={thread}
        view={() => {}}
        openPalette={() => {}}
        saved={() => {}}
        trashed={() => {}}
        commands={commands}
        viewActions={null}
        changed={() => {}}
      />,
    ),
  );
  await act(async () => editor.props!.onChange('# Created plan'));
  await act(async () => {
    commands.current!.save();
  });
  let storedAfterTimer: string | null = 'not-checked';
  await act(async () => {
    createHold.resolve({ ...plan, id: 'p-new', revision: 1, text: '# Created plan' });
    await Promise.resolve();
    await Promise.resolve();
    vi.advanceTimersByTime(250);
    storedAfterTimer = localStorage.getItem(key);
  });
  expect(storedAfterTimer).toBeNull();
  expect(localStorage.getItem(key)).toBeNull();
});
