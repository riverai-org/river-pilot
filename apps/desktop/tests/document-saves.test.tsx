// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EditorView } from '@codemirror/view';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act as workflowAct, workflow } from '../src/api';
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
    { initialValue: string; placeholder?: string; onChange(text: string): void } | undefined,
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

const button = (scope: ParentNode, label: string) =>
  [...scope.querySelectorAll('button')].find((item) => item.textContent === label);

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

/** Renders the plan in Editor; returns its commands, whose `save` is the explicit save. */
async function renderPlan() {
  localStorage.setItem('river-pilot-plan-draft-owner-p1-view', 'editor');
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
        viewActions={null}
        changed={() => {}}
      />,
    ),
  );
  return commands;
}
const savePlan = (commands: Awaited<ReturnType<typeof renderPlan>>) =>
  act(async () => {
    commands.current!.save();
  });

const updates = () =>
  vi
    .mocked(workflow)
    .mock.calls.filter(([, operation]) => operation === 'update_plan')
    .map(([, , input]) => input as { revision: number; plan: string });

it('opens a plan not yet created in Editor whatever view was stored', async () => {
  for (const view of ['preview', 'live']) {
    localStorage.setItem('river-pilot-plan-draft-owner-new-view', view);
    editor.props = undefined;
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
    await act(async () => vi.dynamicImportSettled());
    expect(container.querySelector('.plan-editor-stub')).not.toBeNull();
    await act(async () => root.render(<></>));
  }
});

it('switches a plan not yet created to Preview and back before its first save', async () => {
  localStorage.setItem('river-pilot-plan-draft-owner-new-view', 'preview');
  const actions = document.createElement('div');
  document.body.append(actions);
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
        viewActions={actions}
        changed={() => {}}
      />,
    ),
  );
  await act(async () => vi.dynamicImportSettled());
  const toggle = () => actions.querySelector<HTMLButtonElement>('.document-view-toggle')!;
  expect(container.querySelector('.plan-editor-stub')).not.toBeNull();
  expect(toggle().textContent).toBe('Preview');
  await act(async () => toggle().click());
  expect(container.querySelector('.plan-editor-stub')).toBeNull();
  expect(container.querySelector('.plan-preview')).not.toBeNull();
  expect(toggle().textContent).toBe('Editor');
  await act(async () => toggle().click());
  await act(async () => vi.dynamicImportSettled());
  expect(container.querySelector('.plan-editor-stub')).not.toBeNull();
  await act(async () =>
    commands.current!.actions.find((action) => action.label === 'Open preview')!.run(),
  );
  expect(container.querySelector('.plan-preview')).not.toBeNull();
  actions.remove();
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
  const commands = await renderPlan();
  await act(async () => editor.props!.onChange('# Changed'));
  await savePlan(commands);
  await act(async () => editor.props!.onChange('# Ship the fix'));
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# Changed' }));
  expect(editor.props!.initialValue).toBe('# Ship the fix');
  await savePlan(commands);
  expect(updates().at(-1)).toEqual(
    expect.objectContaining({ revision: 2, plan: '# Ship the fix' }),
  );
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
  const opened = await renderPlan();
  await act(async () => editor.props!.onChange('# B'));
  await savePlan(opened);
  await act(async () => root.render(<></>));
  const reopened = await renderPlan();
  await act(async () => first.resolve({ ...plan, revision: 2, text: '# B' }));
  expect(editor.props!.initialValue).toBe('# B');
  await act(async () => editor.props!.onChange('# C'));
  await savePlan(reopened);
  expect(updates().at(-1)).toEqual(expect.objectContaining({ revision: 2, plan: '# C' }));
  expect(container.querySelector('.plan-conflict')).toBeNull();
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
  const commands = await renderPlan();
  await act(async () => editor.props!.onChange('# B'));
  await savePlan(commands);
  await act(async () => editor.props!.onChange('# Ship the fix'));
  server.revision = 2;
  server.text = '# Agent';
  await act(async () => hold.resolve());
  expect(server.text).toBe('# Agent');
  expect(updates().map((input) => [input.revision, input.plan])).toEqual([[1, '# B']]);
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

it('gives a file reopened during a save the version that save wrote', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const first = await renderFile(server);
  await first.type('A');
  await first.save();
  await act(async () => root.render(<></>));
  const reopened = await renderFile(server);
  await act(async () => hold.resolve());
  await reopened.type('B');
  await reopened.save();
  expect(writes(server).map(({ content, hash }) => [content, hash])).toEqual([
    ['# Notes\nA', 'h1'],
    ['# Notes\nAB', 'h2'],
  ]);
  expect(server.disk.content).toBe('# Notes\nAB');
  expect(container.querySelector('.file-conflict')).toBeNull();
});

it('keeps a file draft a queued save needs when the watcher reports the last save', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const { type: typeFile, save } = await renderFile(server);
  await typeFile('A');
  await save();
  await typeFile('C');
  await save();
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

it('keeps a file revert typed during a save that another writer made fail', async () => {
  const server = fileServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  const { type: typeFile, save } = await renderFile(server);
  await typeFile('B');
  await save();
  const view = EditorView.findFromDOM(container.querySelector('.cm-editor') as HTMLElement)!;
  await act(async () =>
    view.dispatch({ changes: { from: view.state.doc.length - 1, to: view.state.doc.length } }),
  );
  server.disk.content = '# Changed elsewhere\n';
  server.disk.hash = 'h9';
  await act(async () => hold.resolve());
  expect(server.disk.content).toBe('# Changed elsewhere\n');
  expect(view.state.doc.toString()).toBe('# Notes\n');
  expect(container.querySelector('.file-conflict')).not.toBeNull();
  expect(
    JSON.parse(
      localStorage.getItem(`river-pilot-file-draft-${fileDraftKey('/repo', server.path, null)}`)!,
    ),
  ).toMatchObject({ text: '# Notes\n' });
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
  localStorage.setItem(
    `river-pilot-file-view-${fileDraftKey('/repo', server.path, null)}`,
    'editor',
  );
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
  const save = () =>
    act(async () => {
      commands.current!.save();
    });
  return { commands, type, save };
}

const writes = (server: ReturnType<typeof fileServer>) =>
  server.calls.filter((call) => call.command === 'write_document');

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
/** Opens the scratchpad's Editor as the thread now reports it. */
const openEditor = async (server: Server) => {
  await report(server);
  await act(async () => button(container, 'Editor')!.click());
};
const typeText = (text: string) =>
  act(async () => {
    const textarea = container.querySelector('textarea')!;
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      textarea,
      text,
    );
    textarea.dispatchEvent(new Event('input', { bubbles: true }));
  });
const saveText = (noun: 'scratchpad' | 'instructions' = 'scratchpad') =>
  act(async () => button(container, `Save ${noun}`)!.click());

it('chains scratchpad saves over the revision each save returned', async () => {
  const server = scratchpadServer();
  await openEditor(server);
  await typeText('A');
  await saveText();
  await openEditor(server);
  await typeText('B');
  await saveText();
  expect(server.saves).toEqual([
    { text: 'A', revision: 3 },
    { text: 'B', revision: 4 },
  ]);
  expect(server.text).toBe('B');
});

it('saves from Editor over the revision a save returned, before the thread reports it', async () => {
  const server = scratchpadServer();
  await openEditor(server);
  await typeText('New notes');
  await saveText();
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('textarea')!.value).toBe('New notes');
  await typeText('Edited notes');
  await saveText();
  expect(server.saves.at(-1)).toEqual({ text: 'Edited notes', revision: 4 });
  expect(server.text).toBe('Edited notes');
});

it('finishes a scratchpad save after its view closes and shows it once reopened', async () => {
  const server = scratchpadServer();
  const hold = deferred<void>();
  server.hold = hold.promise;
  await openEditor(server);
  await typeText('New notes');
  await saveText();
  await act(async () => root.render(<></>));
  await report(server);
  expect(container.querySelector('.instruction-preview')?.textContent).toContain('New notes');
  await act(async () => hold.resolve());
  await report(server);
  const preview = container.querySelector('.instruction-preview')!;
  expect(server.saves).toEqual([{ text: 'New notes', revision: 3 }]);
  expect(preview.textContent).toContain('New notes');
  expect(preview.textContent).not.toContain('Unsaved draft');
});

it('keeps a scratchpad draft stored before revisions as a conflict once the scratchpad moved on', async () => {
  const server = scratchpadServer();
  server.write('Agent notes');
  localStorage.setItem(
    `river-pilot-scratchpad-draft-${server.id}`,
    JSON.stringify({ previous: 'Old notes', text: 'Recovered notes' }),
  );
  await openEditor(server);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  expect(button(container, 'Save scratchpad')!.disabled).toBe(true);
  expect(server.saves).toEqual([]);
  expect(server.text).toBe('Agent notes');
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
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
  expect(button(container, 'Save scratchpad')!.disabled).toBe(true);
  expect(lost.saves).toEqual([]);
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
  ).toMatchObject({ text: 'Old notes' });
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'Saved scratchpad changed',
  );
});

it('takes a newer scratchpad revision whose text the draft still builds on', async () => {
  const server = scratchpadServer();
  await openEditor(server);
  await typeText('Mine');
  server.write('Old notes');
  await report(server);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await saveText();
  expect(server.saves).toEqual([{ text: 'Mine', revision: 4 }]);
  expect(server.text).toBe('Mine');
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
  await act(async () => button(container, 'Editor')!.click());
  await typeText('Beta');
  await saveText('instructions');
  expect(saved).toBe('Beta');
  await act(async () => root.render(instructions()));
  saved = 'Alpha';
  await act(async () => root.render(instructions()));
  expect(container.querySelector('.instruction-preview')?.textContent).toContain('Alpha');
  await act(async () => root.render(<></>));
  await act(async () => root.render(instructions()));
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Alpha');
  expect(preview.textContent).not.toContain('Unsaved draft');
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
  await act(async () => button(container, 'Editor')!.click());
  await typeText('Beta');
  await saveText('instructions');
  await act(async () => root.render(<></>));
  await act(async () => hold.resolve());
  expect(saved).toBe('Beta');
  saved = 'Alpha';
  await act(async () => root.render(instructions()));
  const preview = container.querySelector('.instruction-preview')!;
  expect(preview.textContent).toContain('Alpha');
  expect(preview.textContent).not.toContain('Unsaved draft');
  await act(async () => button(container, 'Editor')!.click());
  expect(container.querySelector('textarea')!.value).toBe('Alpha');
  await typeText('Gamma');
  await saveText('instructions');
  expect(sent.at(-1)).toEqual({ previous: 'Alpha', instructions: 'Gamma' });
  expect(saved).toBe('Gamma');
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
