// @vitest-environment jsdom
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import type { EditorCommands } from '../src/editorCommands';
import type { PlanSummary } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

const workflow = vi.fn();
vi.mock('../src/api', async (original) => ({
  ...(await original<typeof import('../src/api')>()),
  workflow: (...args: unknown[]) => workflow(...args),
}));

const OTHER_PLAN = '10000000-0000-4000-8000-000000000001';
const TEST_THREAD = '20000000-0000-4000-8000-000000000002';
const TEST_WARP = '30000000-0000-4000-8000-000000000003';
const OTHER_BRIEF = 'b71ef000-0000-4000-8000-000000000004';
const TRASHED_PLAN = 'deadbeef-0000-4000-8000-000000000003';
const AMBIGUOUS_A = 'c0ffee00-0000-4000-8000-000000000001';
const AMBIGUOUS_B = 'c0ffee00-0000-4000-8000-000000000002';
const LATER_PLAN = '7777aaaa-1111-4222-8333-444455556666';

function summary(id: string, title: string, extra: Partial<PlanSummary> = {}): PlanSummary {
  return {
    id,
    threadId: 'other-thread',
    kind: 'plan',
    title,
    summary: '',
    revision: 1,
    at: '2026-12-03T20:00:00Z',
    ...extra,
  };
}

const basePlans: PlanSummary[] = [
  summary(OTHER_PLAN, 'Worker rollout plan', { threadId: 'worker-thread' }),
  summary(OTHER_BRIEF, 'Research brief', { kind: 'brief', threadId: 'brief-thread' }),
  summary(TRASHED_PLAN, 'Trashed plan', { threadId: 'worker-thread', trashed: true }),
  summary(AMBIGUOUS_A, 'Twin A', { threadId: 'worker-thread' }),
  summary(AMBIGUOUS_B, 'Twin B', { threadId: 'worker-thread' }),
];

let container: HTMLDivElement;
let root: Root;
let sessionCount: number;
let plansFixture: PlanSummary[];

function mockFiles(files: Record<string, string>) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'watch_document' || command === 'read_document') {
      const path = (args as { path: string }).path;
      const content = files[path];
      if (content === undefined) throw new Error(`Missing test file: ${path}`);
      return { path, content, hash: `hash:${path}` };
    }
    if (command === 'unwatch_document' || command === 'page_preview_close') return undefined;
    if (command === 'page_preview_open') {
      const session = `file-preview-sess-${++sessionCount}`;
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: 'a'.repeat(64),
      };
    }
    return undefined;
  });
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
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  localStorage.clear();
  sessionCount = 0;
  plansFixture = [...basePlans];
  workflow.mockReset();
  workflow.mockImplementation(async (thread: string, operation: string) => {
    if (thread === '' && operation === 'plans') return { plans: plansFixture };
    throw new Error(`Unexpected workflow: ${operation}`);
  });
  vi.mocked(openUrl).mockClear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (Range.prototype as Partial<Range>).getClientRects;
  delete document.documentElement.dataset.mac;
  vi.clearAllMocks();
  vi.unstubAllGlobals();
  vi.resetModules();
});

it('opens plan, brief, artifact, thread, warp, and app-scheme links from an HTML preview in FileEditor even on a cold plan index, while rejecting unsafe schemes', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenBrief, OpenRiverPilotLink, OpenThread, OpenWarp } =
    await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');
  const { rowsStore } = await import('../src/rows');

  const html = `<!doctype html><html><body>
    <a href="plan:${OTHER_PLAN}">Plan</a>
    <a href="brief:${OTHER_BRIEF}">Brief</a>
    <a href="artifact:${OTHER_PLAN.slice(0, 8)}">Artifact prefix</a>
    <a href="thread:${TEST_THREAD}">Thread</a>
    <a href="warp:${TEST_WARP}">Warp</a>
    <a href="river-pilot://thread/${TEST_THREAD}">Deep link</a>
    <a href="javascript:alert(1)">JS</a>
    <a href="data:text/html,hi">Data</a>
  </body></html>`;
  mockFiles({ '/ws/dashboard.html': html });

  const openThread = vi.fn();
  const openBrief = vi.fn();
  const openWarp = vi.fn();
  const openRiverPilotLink = vi.fn();
  const openDocument = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <OpenWarp value={openWarp}>
        <OpenRiverPilotLink value={openRiverPilotLink}>
          <OpenBrief value={openBrief}>
            <OpenThread value={openThread}>
              <FileThread value="cos-thread">
                <FileEditor
                  path="/ws/dashboard.html"
                  cwd="/ws"
                  host={null}
                  active={true}
                  dirtyChanged={vi.fn()}
                  commands={commands}
                  renamed={vi.fn()}
                  viewActions={null}
                  openDocument={openDocument}
                />
              </FileThread>
            </OpenThread>
          </OpenBrief>
        </OpenRiverPilotLink>
      </OpenWarp>,
    );
  });

  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const session = 'file-preview-sess-1';

  // Cold index: clicking plan:<id> owned by ANOTHER thread loads the index on demand and opens it.
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${OTHER_PLAN}` });
  });
  await vi.waitFor(() =>
    expect(openThread).toHaveBeenCalledWith('worker-thread', {
      document: {
        id: `plan:${OTHER_PLAN}`,
        kind: 'plan',
        threadId: 'worker-thread',
        artifactId: OTHER_PLAN,
        artifactKind: 'plan',
      },
    }),
  );

  // Warm index: brief:<id> opens via OpenBrief without calling OpenThread; artifact:<prefix>, thread:<id>, warp:<id>, river-pilot:// all work.
  const threadCallsBeforeBrief = openThread.mock.calls.length;
  await act(async () => {
    deliver({ kind: 'link', session, href: `brief:${OTHER_BRIEF}` });
  });
  expect(openThread).toHaveBeenCalledTimes(threadCallsBeforeBrief);
  expect(openBrief).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ id: OTHER_BRIEF, kind: 'brief', threadId: 'brief-thread' }),
  );

  await act(async () => {
    deliver({ kind: 'link', session, href: `artifact:${OTHER_PLAN.slice(0, 8)}` });
  });
  expect(openThread).toHaveBeenLastCalledWith('worker-thread', {
    document: {
      id: `plan:${OTHER_PLAN}`,
      kind: 'plan',
      threadId: 'worker-thread',
      artifactId: OTHER_PLAN,
      artifactKind: 'plan',
    },
  });

  await act(async () => {
    deliver({ kind: 'link', session, href: `thread:${TEST_THREAD}` });
    deliver({ kind: 'link', session, href: `warp:${TEST_WARP}` });
    deliver({
      kind: 'link',
      session,
      href: `river-pilot://thread/${TEST_THREAD}`,
    });
  });
  expect(openThread).toHaveBeenLastCalledWith(TEST_THREAD);
  expect(openWarp).toHaveBeenCalledExactlyOnceWith(TEST_WARP);
  expect(openRiverPilotLink).toHaveBeenCalledExactlyOnceWith(`river-pilot://thread/${TEST_THREAD}`);

  // A new plan created after the index was cached marks the index stale and refreshes on click.
  plansFixture = [
    ...basePlans,
    summary(LATER_PLAN, 'Newly created plan', { threadId: 'new-owner' }),
  ];
  rowsStore.apply({
    entries: [
      { tbl: 'artifacts', key: LATER_PLAN, thread: 'new-owner', seq: 1, row: { body: {} } },
    ],
    through: 1,
  });
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${LATER_PLAN}` });
  });
  await vi.waitFor(() =>
    expect(openThread).toHaveBeenLastCalledWith('new-owner', {
      document: {
        id: `plan:${LATER_PLAN}`,
        kind: 'plan',
        threadId: 'new-owner',
        artifactId: LATER_PLAN,
        artifactKind: 'plan',
      },
    }),
  );

  // Trashed, unknown, ambiguous plan references and unsafe schemes do not navigate or open URLs.
  const threadCalls = openThread.mock.calls.length;
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${TRASHED_PLAN}` });
    deliver({ kind: 'link', session, href: 'plan:12345678' });
    deliver({ kind: 'link', session, href: 'plan:c0ffee00' });
    deliver({ kind: 'link', session, href: 'javascript:alert(1)' });
    deliver({ kind: 'link', session, href: 'data:text/html,<script>alert(1)</script>' });
    deliver({ kind: 'link', session, href: 'vbscript:msgbox(1)' });
  });
  expect(openThread).toHaveBeenCalledTimes(threadCalls);
  expect(openDocument).not.toHaveBeenCalled();
  expect(openUrl).not.toHaveBeenCalled();
});

it('handles plan, brief, artifact, warp, and app-scheme links consistently in FileEditor rendered Markdown preview and rejects unsafe schemes', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const {
    FileThread,
    OpenBrief,
    OpenRiverPilotLink,
    OpenThread,
    OpenWarp,
    ThreadDirectory,
    ThreadTitles,
  } = await import('../src/hooks');

  const md = [
    `See [Worker plan](plan:${OTHER_PLAN}) and [Research brief](brief:${OTHER_BRIEF}) and [By prefix](artifact:${OTHER_PLAN.slice(0, 8)}).`,
    `Also [@Worker](thread:${TEST_THREAD}), [Warp](warp:${TEST_WARP}), [Deep](river-pilot://thread/${TEST_THREAD}).`,
    `Unsafe: [JS](javascript:alert(1)) [Data](data:text/html,hi).`,
  ].join('\n\n');
  mockFiles({ '/ws/notes.md': md });

  const openThread = vi.fn();
  const openBrief = vi.fn();
  const openWarp = vi.fn();
  const openRiverPilotLink = vi.fn();
  const openDocument = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <OpenWarp value={openWarp}>
        <OpenRiverPilotLink value={openRiverPilotLink}>
          <OpenBrief value={openBrief}>
            <OpenThread value={openThread}>
              <ThreadTitles value={{ [TEST_THREAD]: 'Worker' }}>
                <ThreadDirectory value={[]}>
                  <FileThread value="cos-thread">
                    <FileEditor
                      path="/ws/notes.md"
                      cwd="/ws"
                      host={null}
                      active={true}
                      dirtyChanged={vi.fn()}
                      commands={commands}
                      renamed={vi.fn()}
                      viewActions={null}
                      openDocument={openDocument}
                    />
                  </FileThread>
                </ThreadDirectory>
              </ThreadTitles>
            </OpenThread>
          </OpenBrief>
        </OpenRiverPilotLink>
      </OpenWarp>,
    );
  });

  await vi.waitFor(() => {
    expect(container.querySelectorAll('button[data-link-kind="plan"]')).toHaveLength(2);
    expect(container.querySelectorAll('button[data-link-kind="brief"]')).toHaveLength(1);
  });

  const planButtons = container.querySelectorAll<HTMLButtonElement>(
    'button[data-link-kind="plan"]',
  );
  const briefButton = container.querySelector<HTMLButtonElement>('button[data-link-kind="brief"]')!;
  await act(async () => planButtons[0].click());
  expect(openThread).toHaveBeenLastCalledWith('worker-thread', {
    document: {
      id: `plan:${OTHER_PLAN}`,
      kind: 'plan',
      threadId: 'worker-thread',
      artifactId: OTHER_PLAN,
      artifactKind: 'plan',
    },
  });

  const threadCallsBeforeBrief = openThread.mock.calls.length;
  await act(async () => briefButton.click());
  expect(openThread).toHaveBeenCalledTimes(threadCallsBeforeBrief);
  expect(openBrief).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ id: OTHER_BRIEF, kind: 'brief', threadId: 'brief-thread' }),
  );

  await act(async () => planButtons[1].click());
  expect(openThread).toHaveBeenLastCalledWith('worker-thread', {
    document: {
      id: `plan:${OTHER_PLAN}`,
      kind: 'plan',
      threadId: 'worker-thread',
      artifactId: OTHER_PLAN,
      artifactKind: 'plan',
    },
  });

  const internals = container.querySelectorAll<HTMLAnchorElement>('a.internal-link');
  expect(internals).toHaveLength(2);
  await act(async () => internals[0].click());
  await act(async () => internals[1].click());
  expect(openWarp).toHaveBeenCalledExactlyOnceWith(TEST_WARP);
  expect(openRiverPilotLink).toHaveBeenCalledExactlyOnceWith(`river-pilot://thread/${TEST_THREAD}`);

  // Unsafe schemes are stripped by markdownUrl and never produce active javascript:/data: hrefs.
  expect(container.querySelector('a[href^="javascript:"]')).toBeNull();
  expect(container.querySelector('a[href^="data:"]')).toBeNull();
  expect(openUrl).not.toHaveBeenCalled();
});

it('opens encoded Windows drive and home links from FileEditor rendered Markdown preview without prepending the document directory', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, ThreadDirectory, ThreadTitles } = await import('../src/hooks');

  const docPath = String.raw`C:\repo\README.md`;
  const md = [
    String.raw`Absolute: [shot](C:\images\shot.png)`,
    String.raw`Home: [home](~\notes.md)`,
    String.raw`Relative: [rel](sub\doc.md)`,
  ].join('\n\n');
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'watch_document' || command === 'read_document') {
      const path = (args as { path: string }).path;
      if (path === docPath) return { path, content: md, hash: `hash:${path}` };
      throw new Error(`Missing test file: ${path}`);
    }
    if (command === 'classify_path') {
      const path = (args as { path: string }).path;
      return { path, kind: 'file' };
    }
    if (command === 'unwatch_document') return undefined;
    return undefined;
  });

  const openDocument = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <ThreadTitles value={{}}>
        <ThreadDirectory value={[]}>
          <FileThread value="win-thread">
            <FileEditor
              path={docPath}
              cwd={String.raw`C:\repo`}
              host={null}
              active={true}
              dirtyChanged={vi.fn()}
              commands={commands}
              renamed={vi.fn()}
              viewActions={null}
              openDocument={openDocument}
            />
          </FileThread>
        </ThreadDirectory>
      </ThreadTitles>,
    );
  });

  await vi.waitFor(() => {
    expect(container.querySelectorAll('a.file-reference')).toHaveLength(3);
  });

  const links = [...container.querySelectorAll<HTMLAnchorElement>('a.file-reference')];
  await act(async () => links[0].click());
  await act(async () => links[1].click());
  await act(async () => links[2].click());

  expect(openDocument).toHaveBeenNthCalledWith(1, 'C:%5Cimages%5Cshot.png');
  expect(openDocument).toHaveBeenNthCalledWith(2, '~%5Cnotes.md');
  expect(openDocument).toHaveBeenNthCalledWith(3, String.raw`C:\repo\sub%5Cdoc.md`);
});

it('resolves plan and brief links on demand in FileEditor live preview mode when the plan index is cold', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenBrief, OpenThread } = await import('../src/hooks');
  const { fileDraftKey } = await import('../src/session');
  const { ensureSyntaxTree } = await import('@codemirror/language');
  const { EditorView } = await import('@codemirror/view');

  const path = '/ws/live.md';
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/ws', path, null)}`, 'live');
  mockFiles({
    [path]: `Open [Worker plan](plan:${OTHER_PLAN}) or [Research brief](brief:${OTHER_BRIEF}).`,
  });

  const openThread = vi.fn();
  const openBrief = vi.fn();
  const openDocument = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <OpenBrief value={openBrief}>
        <OpenThread value={openThread}>
          <FileThread value="cos-thread">
            <FileEditor
              path={path}
              cwd="/ws"
              host={null}
              active={true}
              dirtyChanged={vi.fn()}
              commands={commands}
              renamed={vi.fn()}
              viewActions={null}
              openDocument={openDocument}
            />
          </FileThread>
        </OpenThread>
      </OpenBrief>,
    );
  });

  await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull());
  const cmEditor = container.querySelector<HTMLElement>('.cm-editor')!;
  const view = EditorView.findFromDOM(cmEditor)!;
  await act(async () => {
    ensureSyntaxTree(view.state, view.state.doc.length, 10_000);
    view.dispatch({});
  });
  await vi.waitFor(() => expect(container.querySelectorAll('.cm-lp-link')).toHaveLength(2));

  const [planLink, briefLink] = [...container.querySelectorAll<HTMLElement>('.cm-lp-link')];
  await act(async () => {
    planLink.dispatchEvent(
      new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }),
    );
  });
  await vi.waitFor(() =>
    expect(openThread).toHaveBeenCalledWith('worker-thread', {
      document: {
        id: `plan:${OTHER_PLAN}`,
        kind: 'plan',
        threadId: 'worker-thread',
        artifactId: OTHER_PLAN,
        artifactKind: 'plan',
      },
    }),
  );

  const threadCallsBeforeBrief = openThread.mock.calls.length;
  await act(async () => {
    briefLink.dispatchEvent(
      new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }),
    );
  });
  expect(openThread).toHaveBeenCalledTimes(threadCallsBeforeBrief);
  expect(openBrief).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ id: OTHER_BRIEF, kind: 'brief', threadId: 'brief-thread' }),
  );
});

it('supports OpenBrowserTab on macOS for HTML preview web links and respects unmount cancellation during cold plan lookup', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { OpenBrowserTab, OpenThread } = await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');

  let resolvePlans!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolvePlans = resolve;
      }),
  );
  mockFiles({});
  document.documentElement.dataset.mac = '';
  const openBrowserTab = vi.fn();
  const openThread = vi.fn();

  await act(async () => {
    root.render(
      <OpenBrowserTab value={openBrowserTab}>
        <OpenThread value={openThread}>
          <HtmlPreview html="<p>dashboard</p>" name="dashboard.html" host={null} />
        </OpenThread>
      </OpenBrowserTab>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const session = 'file-preview-sess-1';

  await act(async () => {
    deliver({ kind: 'link', session, href: 'https://docs.rs/tokio' });
  });
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
  expect(openUrl).not.toHaveBeenCalled();

  // Start a cold plan lookup, unmount before it resolves, and verify no late navigation occurs.
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${OTHER_PLAN}` });
  });
  await act(async () => root.unmount());
  await act(async () => resolvePlans({ plans: basePlans }));
  expect(openThread).not.toHaveBeenCalled();
});

it('opens plan and warp links via opt-in river-pilot.open postMessage and supersedes in-flight plan lookups when another link opens', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { OpenThread, OpenWarp } = await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');

  let resolvePlans!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolvePlans = resolve;
      }),
  );
  mockFiles({});
  const openThread = vi.fn();
  const openWarp = vi.fn();

  await act(async () => {
    root.render(
      <OpenWarp value={openWarp}>
        <OpenThread value={openThread}>
          <HtmlPreview html="<button>Open</button>" name="dashboard.html" host={null} pageReplies />
        </OpenThread>
      </OpenWarp>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const frame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
  const session = 'file-preview-sess-1';
  frame.focus();

  // Click 1: river-pilot.open starts a cold plan lookup.
  await act(async () => {
    deliver({ kind: 'interact', session, at: Date.now() });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.open', url: `plan:${OTHER_PLAN}` },
      }),
    );
  });
  expect(workflow).toHaveBeenCalledTimes(1);

  // Click 2 before lookup resolves: opens a warp, superseding the pending plan jump.
  await act(async () => {
    deliver({ kind: 'interact', session, at: Date.now() });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.open', url: `warp:${TEST_WARP}` },
      }),
    );
  });
  expect(openWarp).toHaveBeenCalledExactlyOnceWith(TEST_WARP);

  // Resolving the superseded lookup does not yank navigation away.
  await act(async () => resolvePlans({ plans: basePlans }));
  expect(openThread).not.toHaveBeenCalled();

  // Click 3 now that the index is warm: river-pilot.open with plan:<id> opens immediately.
  await act(async () => {
    deliver({ kind: 'interact', session, at: Date.now() });
    window.dispatchEvent(
      new MessageEvent('message', {
        source: frame.contentWindow,
        origin: 'null',
        data: { type: 'river-pilot.open', url: `plan:${OTHER_PLAN}` },
      }),
    );
  });
  expect(openThread).toHaveBeenCalledExactlyOnceWith('worker-thread', {
    document: {
      id: `plan:${OTHER_PLAN}`,
      kind: 'plan',
      threadId: 'worker-thread',
      artifactId: OTHER_PLAN,
      artifactKind: 'plan',
    },
  });
});

it('ignores plan links in HtmlPreview without fetching when OpenThread is absent', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');

  mockFiles({});
  await act(async () => {
    root.render(<HtmlPreview html="<p>standalone</p>" name="standalone.html" host={null} />);
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

  await act(async () => {
    deliver({ kind: 'link', session: 'file-preview-sess-1', href: `plan:${OTHER_PLAN}` });
  });
  expect(workflow).not.toHaveBeenCalled();
  expect(openUrl).not.toHaveBeenCalled();
});

it('handles repeated clicks during an in-flight warm-but-stale refresh without dropping navigation', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { OpenThread } = await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');
  const { rowsStore } = await import('../src/rows');

  mockFiles({});
  const openThread = vi.fn();
  await act(async () => {
    root.render(
      <OpenThread value={openThread}>
        <HtmlPreview html="<p>dashboard</p>" name="dashboard.html" host={null} />
      </OpenThread>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const session = 'file-preview-sess-1';

  // Warm the index with basePlans.
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${OTHER_PLAN}` });
  });
  await vi.waitFor(() => expect(openThread).toHaveBeenCalledTimes(1));

  // Invalidate the warm index and defer its replacement fetch.
  let resolveRefresh!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolveRefresh = resolve;
      }),
  );
  rowsStore.apply({
    entries: [
      { tbl: 'artifacts', key: LATER_PLAN, thread: 'new-owner', seq: 1, row: { body: {} } },
    ],
    through: 1,
  });

  // Two rapid clicks on the new plan while the refresh is in flight.
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${LATER_PLAN}` });
    deliver({ kind: 'link', session, href: `plan:${LATER_PLAN}` });
  });
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(openThread).toHaveBeenCalledTimes(1);

  await act(async () => {
    resolveRefresh({
      plans: [...basePlans, summary(LATER_PLAN, 'Newly created plan', { threadId: 'new-owner' })],
    });
  });
  expect(openThread).toHaveBeenCalledTimes(2);
  expect(openThread).toHaveBeenLastCalledWith('new-owner', {
    document: {
      id: `plan:${LATER_PLAN}`,
      kind: 'plan',
      threadId: 'new-owner',
      artifactId: LATER_PLAN,
      artifactKind: 'plan',
    },
  });
});

it('cancels a pending live-preview plan lookup when switching away from its tab and reports failed lookups', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenThread } = await import('../src/hooks');
  const { fileDraftKey } = await import('../src/session');
  const { ensureSyntaxTree } = await import('@codemirror/language');
  const { EditorView } = await import('@codemirror/view');

  const path = '/ws/live-cancel.md';
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/ws', path, null)}`, 'live');
  mockFiles({ [path]: `Open [Worker plan](plan:${OTHER_PLAN}).` });

  let resolvePlans!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolvePlans = resolve;
      }),
  );

  const openThread = vi.fn();
  const commands = createRef<EditorCommands>();
  const renderEditor = async (active: boolean) => {
    await act(async () => {
      root.render(
        <OpenThread value={openThread}>
          <FileThread value="cos-thread">
            <FileEditor
              path={path}
              cwd="/ws"
              host={null}
              active={active}
              dirtyChanged={vi.fn()}
              commands={commands}
              renamed={vi.fn()}
              viewActions={null}
              openDocument={vi.fn()}
            />
          </FileThread>
        </OpenThread>,
      );
    });
  };

  await renderEditor(true);
  await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull());
  const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
  await act(async () => {
    ensureSyntaxTree(view.state, view.state.doc.length, 10_000);
    view.dispatch({});
  });
  await vi.waitFor(() => expect(container.querySelector('.cm-lp-link')).not.toBeNull());

  // Start deferred lookup, then switch away from the tab (active={false}) before it resolves.
  const link = container.querySelector<HTMLElement>('.cm-lp-link')!;
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }));
  });
  await renderEditor(false);
  await act(async () => resolvePlans({ plans: basePlans }));
  expect(openThread).not.toHaveBeenCalled();

  // Switch back to the tab and fail the next lookup: reports error to owning thread via report().
  await renderEditor(true);
  const { rowsStore } = await import('../src/rows');
  rowsStore.apply({
    entries: [{ tbl: 'artifacts', key: 'err', thread: 'worker-thread', seq: 2, row: { body: {} } }],
    through: 2,
  });
  workflow.mockRejectedValueOnce(new Error('plans unavailable'));
  await act(async () => {
    link.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }));
  });
  await vi.waitFor(() =>
    expect(invoke).toHaveBeenCalledWith('act', {
      action: { action: 'report_error', id: 'cos-thread', error: 'plans unavailable' },
    }),
  );
  expect(openThread).not.toHaveBeenCalled();
});

it('cancels pending HtmlPreview plan lookup when navigation moves and reports failed lookups to the owning thread', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { FileThread, OpenThread } = await import('../src/hooks');
  const { createNavigation, NavigationContext } = await import('../src/navigation');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');

  const navStorage = new Map<string, string>();
  const history = createNavigation(
    { thread: 'cos-thread' },
    {
      getItem: (key) => navStorage.get(key) ?? null,
      setItem: (key, value) => void navStorage.set(key, value),
    },
  );
  let resolvePlans!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolvePlans = resolve;
      }),
  );
  mockFiles({});
  const openThread = vi.fn();

  await act(async () => {
    root.render(
      <NavigationContext value={{ history, entry: history.getState().current }}>
        <OpenThread value={openThread}>
          <FileThread value="cos-thread">
            <HtmlPreview html="<p>dashboard</p>" name="dashboard.html" host={null} />
          </FileThread>
        </OpenThread>
      </NavigationContext>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const session = 'file-preview-sess-1';

  // Start deferred lookup, then move navigation elsewhere before it resolves.
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${OTHER_PLAN}` });
  });
  history.navigate({ thread: 'other-thread' });
  await act(async () => resolvePlans({ plans: basePlans }));
  expect(openThread).not.toHaveBeenCalled();

  // A failed on-demand lookup while still on the same navigation entry reports to the owning thread.
  const { rowsStore } = await import('../src/rows');
  rowsStore.apply({
    entries: [{ tbl: 'artifacts', key: 'err', thread: 'worker-thread', seq: 3, row: { body: {} } }],
    through: 3,
  });
  workflow.mockRejectedValueOnce(new Error('plans unavailable'));
  await act(async () => {
    deliver({ kind: 'link', session, href: `plan:${OTHER_PLAN}` });
  });
  await vi.waitFor(() =>
    expect(invoke).toHaveBeenCalledWith('act', {
      action: { action: 'report_error', id: 'cos-thread', error: 'plans unavailable' },
    }),
  );
});

it('stops invalidated HtmlPreview prefix revalidation when unmounted before the first fetch settles', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { OpenThread } = await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');
  const { rowsStore } = await import('../src/rows');

  let resolveFirst!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolveFirst = resolve;
      }),
  );
  mockFiles({});
  const openThread = vi.fn();

  await act(async () => {
    root.render(
      <OpenThread value={openThread}>
        <HtmlPreview html="<p>dashboard</p>" name="dashboard.html" host={null} />
      </OpenThread>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());

  await act(async () => {
    deliver({
      kind: 'link',
      session: 'file-preview-sess-1',
      href: `plan:${OTHER_PLAN.slice(0, 8)}`,
    });
  });
  expect(workflow).toHaveBeenCalledTimes(1);

  // Mid-flight key-less peer update would trigger a revalidation fetch, but unmounting stops it.
  rowsStore.peer({ threadId: 'noisy-peer', changed: true });
  await act(async () => root.unmount());
  await act(async () => resolveFirst({ plans: basePlans }));

  expect(workflow).toHaveBeenCalledTimes(1);
  expect(openThread).not.toHaveBeenCalled();
});

it('routes rendered Markdown PlanReference chips through on-demand resolution for stale owners and failed refreshes', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenThread, ThreadDirectory, ThreadTitles } = await import('../src/hooks');
  const { rowsStore } = await import('../src/rows');

  mockFiles({ '/ws/plan-chips.md': `See [Worker plan](plan:${OTHER_PLAN}).` });
  const openThread = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <OpenThread value={openThread}>
        <ThreadTitles value={{}}>
          <ThreadDirectory value={[]}>
            <FileThread value="cos-thread">
              <FileEditor
                path="/ws/plan-chips.md"
                cwd="/ws"
                host={null}
                active={true}
                dirtyChanged={vi.fn()}
                commands={commands}
                renamed={vi.fn()}
                viewActions={null}
                openDocument={vi.fn()}
              />
            </FileThread>
          </ThreadDirectory>
        </ThreadTitles>
      </OpenThread>,
    );
  });

  await vi.waitFor(() =>
    expect(container.querySelector('button[data-link-kind="plan"]')).not.toBeNull(),
  );

  // Plan transfers to a new owner while the refresh is still in flight; clicking the chip
  // waits for fresh resolution instead of navigating to the stale owner.
  let resolveTransferred!: (value: { plans: PlanSummary[] }) => void;
  workflow.mockImplementationOnce(
    () =>
      new Promise<{ plans: PlanSummary[] }>((resolve) => {
        resolveTransferred = resolve;
      }),
  );
  rowsStore.apply({
    entries: [
      { tbl: 'artifacts', key: OTHER_PLAN, thread: 'delegated-thread', seq: 1, row: { body: {} } },
    ],
    through: 1,
  });

  const chip = container.querySelector<HTMLButtonElement>('button[data-link-kind="plan"]')!;
  await act(async () => chip.click());
  expect(openThread).not.toHaveBeenCalled();

  await act(async () =>
    resolveTransferred({
      plans: [summary(OTHER_PLAN, 'Worker rollout plan', { threadId: 'delegated-thread' })],
    }),
  );
  await vi.waitFor(() =>
    expect(openThread).toHaveBeenCalledExactlyOnceWith('delegated-thread', {
      document: {
        id: `plan:${OTHER_PLAN}`,
        kind: 'plan',
        threadId: 'delegated-thread',
        artifactId: OTHER_PLAN,
        artifactKind: 'plan',
      },
    }),
  );

  // When a subsequent refresh fails, clicking the chip retries and reports the failure to the thread.
  workflow.mockRejectedValueOnce(new Error('plans offline'));
  workflow.mockRejectedValueOnce(new Error('plans offline'));
  rowsStore.apply({
    entries: [
      { tbl: 'artifacts', key: OTHER_PLAN, thread: 'delegated-thread', seq: 2, row: { body: {} } },
    ],
    through: 2,
  });
  await vi.waitFor(() => expect(workflow).toHaveBeenCalledTimes(3));

  await act(async () => chip.click());
  await vi.waitFor(() =>
    expect(invoke).toHaveBeenCalledWith('act', {
      action: {
        action: 'report_error',
        id: 'cos-thread',
        error: `Opening the link plan:${OTHER_PLAN}: plans offline`,
      },
    }),
  );
});

it('keeps explicit Markdown plan links clickable to recover when the initial index load fails', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenThread, ThreadDirectory, ThreadTitles } = await import('../src/hooks');

  workflow.mockRejectedValueOnce(new Error('initial outage'));
  mockFiles({
    '/ws/cold-fail.md': `See [Worker plan](plan:${OTHER_PLAN}) and bare ${OTHER_PLAN.slice(0, 8)}.`,
  });
  const openThread = vi.fn();
  const commands = createRef<EditorCommands>();

  await act(async () => {
    root.render(
      <OpenThread value={openThread}>
        <ThreadTitles value={{}}>
          <ThreadDirectory value={[]}>
            <FileThread value="cos-thread">
              <FileEditor
                path="/ws/cold-fail.md"
                cwd="/ws"
                host={null}
                active={true}
                dirtyChanged={vi.fn()}
                commands={commands}
                renamed={vi.fn()}
                viewActions={null}
                openDocument={vi.fn()}
              />
            </FileThread>
          </ThreadDirectory>
        </ThreadTitles>
      </OpenThread>,
    );
  });

  // Initial load failed: explicit link stays clickable as an internal-link fallback,
  // while the bare prose ID stays plain text.
  await vi.waitFor(() => expect(workflow).toHaveBeenCalledTimes(1));
  const fallbackLinks = container.querySelectorAll<HTMLAnchorElement>('a.internal-link');
  expect(fallbackLinks).toHaveLength(1);
  expect(fallbackLinks[0].textContent).toBe('Worker plan');

  // Clicking the fallback retries on demand, recovers the index, and opens the owner thread.
  await act(async () => fallbackLinks[0].click());
  await vi.waitFor(() =>
    expect(openThread).toHaveBeenCalledExactlyOnceWith('worker-thread', {
      document: {
        id: `plan:${OTHER_PLAN}`,
        kind: 'plan',
        threadId: 'worker-thread',
        artifactId: OTHER_PLAN,
        artifactKind: 'plan',
      },
    }),
  );
});

it('opens HtmlPreview web links in the system default browser when external is set, while preserving plain-click and non-web link behavior', async () => {
  const { HtmlPreview } = await import('../src/HtmlPreview');
  const { OpenBrowserTab, OpenThread } = await import('../src/hooks');
  const { deliverPagePreview: deliver } = await import('../src/pagePreview');

  mockFiles({});
  document.documentElement.dataset.mac = '';
  const openBrowserTab = vi.fn();
  const openThread = vi.fn();

  await act(async () => {
    root.render(
      <OpenBrowserTab value={openBrowserTab}>
        <OpenThread value={openThread}>
          <HtmlPreview html="<p>dashboard</p>" name="dashboard.html" host={null} />
        </OpenThread>
      </OpenBrowserTab>,
    );
  });
  await vi.waitFor(() => expect(container.querySelector('iframe.html-preview')).not.toBeNull());
  const session = 'file-preview-sess-1';

  // Plain click opens in internal browser tab on macOS.
  await act(async () => {
    deliver({ kind: 'link', session, href: 'https://docs.rs/tokio' });
  });
  expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
  expect(openUrl).not.toHaveBeenCalled();

  // Modifier click (`external: true`) bypasses OpenBrowserTab and opens system default browser.
  openBrowserTab.mockClear();
  await act(async () => {
    deliver({ kind: 'link', session, href: 'https://docs.rs/tokio', external: true });
  });
  expect(openBrowserTab).not.toHaveBeenCalled();
  expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');

  // Non-web links (plan:, thread:) keep their in-app behavior even when `external: true`.
  vi.mocked(openUrl).mockClear();
  await act(async () => {
    deliver({ kind: 'link', session, href: `thread:${TEST_THREAD}`, external: true });
  });
  expect(openThread).toHaveBeenCalledExactlyOnceWith(TEST_THREAD);
  expect(openUrl).not.toHaveBeenCalled();
  expect(openBrowserTab).not.toHaveBeenCalled();
});

it('opens LivePreview web links in the system default browser on Cmd+click (macOS) and Ctrl+click (Linux) without hijacking the side panel', async () => {
  const { default: FileEditor } = await import('../src/FileEditor');
  const { FileThread, OpenBrowserTab, OpenThread } = await import('../src/hooks');
  const { fileDraftKey } = await import('../src/session');
  const { ensureSyntaxTree } = await import('@codemirror/language');
  const { EditorView } = await import('@codemirror/view');

  const path = '/ws/live-web.md';
  localStorage.setItem(`river-pilot-file-view-${fileDraftKey('/ws', path, null)}`, 'live');
  mockFiles({
    [path]: [
      `Read [Docs](https://docs.rs/tokio) or [Worker plan](plan:${OTHER_PLAN}).`,
      '',
      '| Link |',
      '| --- |',
      '| [Table Docs](https://example.com/table) |',
    ].join('\n'),
  });
  document.documentElement.dataset.mac = '';
  const openBrowserTab = vi.fn();
  const openThread = vi.fn();
  const commands = createRef<EditorCommands>();

  const platform = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  try {
    await act(async () => {
      root.render(
        <OpenBrowserTab value={openBrowserTab}>
          <OpenThread value={openThread}>
            <FileThread value="cos-thread">
              <FileEditor
                path={path}
                cwd="/ws"
                host={null}
                active={true}
                dirtyChanged={vi.fn()}
                commands={commands}
                renamed={vi.fn()}
                viewActions={null}
                openDocument={vi.fn()}
              />
            </FileThread>
          </OpenThread>
        </OpenBrowserTab>,
      );
    });

    await vi.waitFor(() => expect(container.querySelector('.cm-editor')).not.toBeNull());
    const view = EditorView.findFromDOM(container.querySelector<HTMLElement>('.cm-editor')!)!;
    await act(async () => {
      ensureSyntaxTree(view.state, view.state.doc.length, 10_000);
      view.dispatch({});
    });
    await vi.waitFor(() => {
      expect(container.querySelectorAll('.cm-lp-link')).toHaveLength(2);
      expect(container.querySelector('.cm-lp-block a.web-link')).not.toBeNull();
    });

    const liveWebLink = () =>
      container.querySelector<HTMLElement>('.cm-lp-link[data-href="https://docs.rs/tokio"]')!;
    const planLink = container.querySelector<HTMLElement>(
      `.cm-lp-link[data-href="plan:${OTHER_PLAN}"]`,
    )!;
    const tableLink = container.querySelector<HTMLAnchorElement>('.cm-lp-block a.web-link')!;

    const clickLink = async (el: HTMLElement, init: MouseEventInit = {}) => {
      await act(async () => {
        const coords = {
          bubbles: true,
          cancelable: true,
          button: 0,
          clientX: 20,
          clientY: 20,
          ...init,
        };
        el.dispatchEvent(new MouseEvent('mousedown', coords));
        el.dispatchEvent(new MouseEvent('mouseup', coords));
        el.dispatchEvent(new MouseEvent('click', { ...coords, detail: 1 }));
      });
    };

    // Inline web link tooltip advertises Cmd+click on macOS.
    expect(liveWebLink().getAttribute('title')).toBe(
      'https://docs.rs/tokio\n⌘-click to open in browser',
    );

    // macOS Ctrl+click and Cmd+Ctrl+click on inline web link are ignored.
    await clickLink(liveWebLink(), { ctrlKey: true });
    await clickLink(liveWebLink(), { metaKey: true, ctrlKey: true });
    expect(openUrl).not.toHaveBeenCalled();
    expect(openBrowserTab).not.toHaveBeenCalled();

    // macOS Cmd+Shift+click does not open externally (left to CodeMirror selection).
    await clickLink(liveWebLink(), { metaKey: true, shiftKey: true });
    expect(openUrl).not.toHaveBeenCalled();
    expect(openBrowserTab).not.toHaveBeenCalled();

    // mousedown alone does NOT open the external browser; drag/cancel/blur also reject it.
    const dragTarget = liveWebLink();
    await act(async () => {
      dragTarget.dispatchEvent(
        new MouseEvent('mousedown', {
          bubbles: true,
          cancelable: true,
          button: 0,
          metaKey: true,
          clientX: 20,
          clientY: 20,
        }),
      );
    });
    expect(openUrl).not.toHaveBeenCalled();

    // Drag >= 4px before mouseup/click cancels external opening.
    await act(async () => {
      window.dispatchEvent(
        new MouseEvent('mousemove', {
          bubbles: true,
          buttons: 1,
          metaKey: true,
          clientX: 50,
          clientY: 20,
        }),
      );
      dragTarget.dispatchEvent(
        new MouseEvent('mouseup', {
          bubbles: true,
          button: 0,
          metaKey: true,
          clientX: 50,
          clientY: 20,
        }),
      );
      dragTarget.dispatchEvent(
        new MouseEvent('click', {
          bubbles: true,
          cancelable: true,
          button: 0,
          detail: 1,
          metaKey: true,
          clientX: 50,
          clientY: 20,
        }),
      );
    });
    expect(openUrl).not.toHaveBeenCalled();
    expect(openBrowserTab).not.toHaveBeenCalled();

    // Pointer cancel or window blur between press and click cancels external opening.
    for (const cancelEvent of ['pointercancel', 'blur']) {
      const target = liveWebLink();
      await act(async () => {
        target.dispatchEvent(
          new MouseEvent('mousedown', {
            bubbles: true,
            cancelable: true,
            button: 0,
            metaKey: true,
            clientX: 20,
            clientY: 20,
          }),
        );
        window.dispatchEvent(new Event(cancelEvent));
        target.dispatchEvent(
          new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
            button: 0,
            detail: 1,
            metaKey: true,
            clientX: 20,
            clientY: 20,
          }),
        );
      });
      expect(openUrl).not.toHaveBeenCalled();
    }

    // Selection created between mousedown and click cancels external opening.
    const selTarget = liveWebLink();
    await act(async () => {
      selTarget.dispatchEvent(
        new MouseEvent('mousedown', {
          bubbles: true,
          cancelable: true,
          button: 0,
          metaKey: true,
          clientX: 20,
          clientY: 20,
        }),
      );
      const range = document.createRange();
      range.selectNodeContents(selTarget);
      window.getSelection()?.removeAllRanges();
      window.getSelection()?.addRange(range);
      selTarget.dispatchEvent(
        new MouseEvent('mouseup', {
          bubbles: true,
          button: 0,
          metaKey: true,
          clientX: 20,
          clientY: 20,
        }),
      );
      selTarget.dispatchEvent(
        new MouseEvent('click', {
          bubbles: true,
          cancelable: true,
          button: 0,
          detail: 1,
          metaKey: true,
          clientX: 20,
          clientY: 20,
        }),
      );
    });
    expect(openUrl).not.toHaveBeenCalled();
    window.getSelection()?.removeAllRanges();

    // Completed zero-drag macOS Cmd+click on inline web link opens system default browser, not side panel.
    await clickLink(liveWebLink(), { metaKey: true });
    expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
    expect(openBrowserTab).not.toHaveBeenCalled();

    // Non-web inline link still opens in-app on Cmd+click.
    vi.mocked(openUrl).mockClear();
    await act(async () => {
      planLink.dispatchEvent(
        new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }),
      );
    });
    await vi.waitFor(() =>
      expect(openThread).toHaveBeenCalledExactlyOnceWith('worker-thread', {
        document: {
          id: `plan:${OTHER_PLAN}`,
          kind: 'plan',
          threadId: 'worker-thread',
          artifactId: OTHER_PLAN,
          artifactKind: 'plan',
        },
      }),
    );
    expect(openUrl).not.toHaveBeenCalled();

    // Table block web link (rendered Markdown): plain click opens browser tab; Cmd+click opens system browser.
    await act(async () => tableLink.click());
    expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://example.com/table');
    expect(openUrl).not.toHaveBeenCalled();

    openBrowserTab.mockClear();
    await clickLink(tableLink, { metaKey: true });
    expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://example.com/table');
    expect(openBrowserTab).not.toHaveBeenCalled();

    // Linux/Windows: Meta-only and Ctrl+Meta do NOT open inline web links externally;
    // completed zero-drag Ctrl+click opens in system default browser.
    for (const nonMac of ['Linux x86_64', 'Win32']) {
      platform.mockReturnValue(nonMac);
      vi.mocked(openUrl).mockClear();
      openBrowserTab.mockClear();

      await clickLink(liveWebLink(), { metaKey: true });
      await clickLink(liveWebLink(), { ctrlKey: true, metaKey: true });
      expect(openUrl).not.toHaveBeenCalled();
      expect(openBrowserTab).not.toHaveBeenCalled();

      await clickLink(liveWebLink(), { ctrlKey: true });
      expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
      expect(openBrowserTab).not.toHaveBeenCalled();
    }
  } finally {
    platform.mockRestore();
  }
});
