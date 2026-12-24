// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { workflow } from '../src/api';
import { DocumentReader } from '../src/DocumentReader';
import FileEditor from '../src/FileEditor';
import { DaemonCapabilities } from '../src/hooks';
import { parseMarkdownTree } from '../src/markdownTree';
import { deliverPagePreview } from '../src/pagePreview';
import { rememberSavedPlan } from '../src/planStore';
import { setReaderDocument } from '../src/readerStore';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Artifact, type Thread } from '../src/types';
import type { WorkspaceTab } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return {
    workflow: vi.fn(),
    act: vi.fn(),
    backend: vi.fn(),
    saveThread: vi.fn(),
    isLinkError,
    LinkError,
  };
});
vi.mock('../src/PlanEditor', () => ({ default: () => <div /> }));
/** Parses held back until `parsed` runs them, as the worker's are on a cold cache. */
const parses = vi.hoisted((): (() => void)[] => []);
vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: () => undefined,
  parseDocumentMarkdown: (text: string) =>
    new Promise((resolve) => parses.push(() => resolve(parseMarkdownTree(text)))),
}));

const VIEWPORT = 400;
const LINE = 100;
const markdown = (lines: number) =>
  Array.from({ length: lines }, (_, index) => `Line ${index}`).join('\n\n');
const HTML = '<!doctype html><html><body><p>Brief</p></body></html>';

const thread = (id: string) =>
  ({ id, title: id, cwd: '/repo', placement: 'active', status: 'idle', warp: null }) as Thread;
const threads = [thread('reading'), thread('other')];
let artifacts: Artifact[];
const artifact = (id: string, kind: 'plan' | 'brief', text: string, html?: string): Artifact => ({
  id,
  threadId: 'reading',
  kind,
  title: id,
  summary: '',
  text,
  html,
  revision: 1,
  at: '2026-11-02T23:00:00Z',
});
const tabOf = ({ id, kind }: Artifact): WorkspaceTab => ({
  id: `plan:${id}`,
  kind: 'plan',
  artifactId: id,
  threadId: 'reading',
  artifactKind: kind,
});

let container: HTMLDivElement;
let root: Root;
let sessions: number;
let observers: Set<(entries: never[]) => void>;
let scrolled: Set<Element>;
/** Lines that take up room so far: a diagram or picture still loading holds back the rest. */
let drawn: number;

/** A layout for jsdom: a line of text is 100px tall, and a hidden element has no size or scroll. */
function layOut() {
  const tops = new WeakMap<Element, number>();
  const furthest = (element: Element) =>
    element.closest('[hidden]')
      ? 0
      : Math.max(
          0,
          Math.min(drawn, element.querySelectorAll('.markdown p, .plan-task').length) * LINE -
            VIEWPORT,
        );
  Object.defineProperty(HTMLElement.prototype, 'scrollTop', {
    configurable: true,
    get(this: HTMLElement) {
      return Math.min(tops.get(this) ?? 0, furthest(this));
    },
    set(this: HTMLElement, top: number) {
      const next = Math.max(0, Math.min(top, furthest(this)));
      if (next === this.scrollTop) return;
      tops.set(this, next);
      scrolled.add(this);
    },
  });
}

/** Two frames of a browser: the scroll events of what moved, then the resize observers. */
const paint = () =>
  act(async () => {
    for (let frame = 0; frame < 2; frame++) {
      for (const element of scrolled) {
        scrolled.delete(element);
        element.dispatchEvent(new Event('scroll'));
      }
      for (const changed of [...observers]) changed([]);
    }
  });
const parsed = async () => {
  await act(async () => {
    for (const parse of parses.splice(0)) parse();
  });
  await paint();
};
const scrollTo = async (element: HTMLElement, top: number) => {
  element.scrollTop = top;
  await paint();
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessions = 0;
  observers = new Set();
  scrolled = new Set();
  parses.length = 0;
  drawn = Infinity;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(private readonly changed: (entries: never[]) => void) {}
      observe() {
        observers.add(this.changed);
      }
      disconnect() {
        observers.delete(this.changed);
      }
    },
  );
  localStorage.clear();
  layOut();
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command !== 'page_preview_open') return undefined;
    const session = `session-${++sessions}`;
    return { session, url: `river-pilot-page://${session}/`, sha256: '' };
  });
  vi.mocked(workflow).mockImplementation(async (_thread, operation, input) =>
    operation === 'plan'
      ? artifacts.find(({ id }) => id === (input as { id: string }).id)
      : new Promise(() => {}),
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  delete (HTMLElement.prototype as Partial<HTMLElement>).scrollTop;
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

/** Shows `id`'s thread in a workspace pane mounted afresh, as the app does on each switch. */
async function show(id: string) {
  await act(async () =>
    root.render(
      <RecordPane
        key={id}
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={null}
        visible
        config={defaultConfig}
        warps={[]}
        threads={threads}
        reveal={() => {}}
        thread={threads.find((item) => item.id === id)!}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
  await paint();
}
const open = (tabs: WorkspaceTab[], active: string) =>
  localStorage.setItem(
    'river-pilot-workspace-reading',
    JSON.stringify({ tabs, active, document: '' }),
  );
const revise = (next: Artifact) => act(async () => rememberSavedPlan(next));
const preview = (id: string) =>
  container.querySelector<HTMLElement>(`[id="panel-plan:${id}"] .plan-preview`)!;

describe.each(['plan', 'brief'] as const)('a Markdown %s', (kind) => {
  it('comes back to its place once the pictures above it load, on every return', async () => {
    const shown = artifact(`pictures-${kind}`, kind, markdown(40));
    artifacts = [shown];
    open([tabOf(shown)], tabOf(shown).id);
    await show('reading');
    await parsed();
    await scrollTo(preview(shown.id), 2000);
    for (let visit = 0; visit < 2; visit++) {
      await show('other');
      drawn = 10;
      await show('reading');
      await parsed();
      expect(preview(shown.id).scrollTop).toBe(600);
      drawn = Infinity;
      await paint();
      expect(preview(shown.id).scrollTop).toBe(2000);
    }
  });

  it('comes back to its place in a pane that was closed on the way back', async () => {
    const shown = artifact(`hidden-${kind}`, kind, markdown(40));
    artifacts = [shown];
    open([tabOf(shown)], tabOf(shown).id);
    await show('reading');
    await parsed();
    await scrollTo(preview(shown.id), 2000);
    await show('other');
    container.hidden = true;
    await show('reading');
    await parsed();
    expect(preview(shown.id).scrollTop).toBe(0);
    container.hidden = false;
    await paint();
    expect(preview(shown.id).scrollTop).toBe(2000);
  });
});

it('brings a plan back to its place when its text is parsed again below a long task list', async () => {
  const shown: Artifact = {
    ...artifact('tasks', 'plan', markdown(40)),
    todos: Array.from({ length: 12 }, (_, index) => ({
      id: `${index}`,
      content: `Task ${index}`,
      status: 'pending' as const,
    })),
  };
  artifacts = [shown];
  open([tabOf(shown)], tabOf(shown).id);
  await show('reading');
  await parsed();
  await scrollTo(preview(shown.id), 2000);
  await show('other');
  await show('reading');
  expect(preview(shown.id).scrollTop).toBeGreaterThan(0);
  await parsed();
  expect(preview(shown.id).scrollTop).toBe(2000);
});

it('shows the end of a document made shorter while away, and keeps the place for when it grows back', async () => {
  const shown = artifact('shortened', 'plan', markdown(40));
  artifacts = [shown];
  open([tabOf(shown)], tabOf(shown).id);
  await show('reading');
  await parsed();
  await scrollTo(preview(shown.id), 2000);
  await show('other');
  await revise({ ...shown, revision: 2, text: markdown(10) });
  await show('reading');
  await parsed();
  expect(preview(shown.id).scrollTop).toBe(600);
  await show('other');
  await revise({ ...shown, revision: 3, text: markdown(60) });
  await show('reading');
  await parsed();
  expect(preview(shown.id).scrollTop).toBe(2000);
});

it('leaves a document where the user scrolls it while it still renders', async () => {
  const shown = artifact('early', 'plan', markdown(40));
  artifacts = [shown];
  open([tabOf(shown)], tabOf(shown).id);
  await show('reading');
  await parsed();
  await scrollTo(preview(shown.id), 2000);
  await show('other');
  await revise({ ...shown, revision: 2, text: markdown(10) });
  await show('reading');
  await parsed();
  await scrollTo(preview(shown.id), 300);
  await show('other');
  await revise({ ...shown, revision: 3, text: markdown(60) });
  await show('reading');
  await parsed();
  expect(preview(shown.id).scrollTop).toBe(300);
});

/** The frame on screen, and what the window posts to it once its page has loaded. */
async function loadFrame() {
  const frame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
  const post = vi.spyOn(frame.contentWindow!, 'postMessage').mockImplementation(() => {});
  await act(async () => frame.dispatchEvent(new Event('load')));
  return post.mock.calls.map(([message]) => message as unknown);
}

it('sends an HTML brief back to its place after a thread switch, also with a new revision', async () => {
  const shown = artifact('html', 'brief', 'Brief', HTML);
  artifacts = [shown];
  open([tabOf(shown)], tabOf(shown).id);
  await show('reading');
  expect(await loadFrame()).toEqual([]);
  await act(async () =>
    deliverPagePreview({ kind: 'scroll', session: `session-${sessions}`, top: 1800 }),
  );
  await show('other');
  await show('reading');
  expect(await loadFrame()).toEqual([{ type: 'river-pilot.scroll', top: 1800 }]);
  await show('other');
  await revise({ ...shown, revision: 2, html: HTML.replace('Brief', 'Revised') });
  await show('reading');
  expect(await loadFrame()).toEqual([{ type: 'river-pilot.scroll', top: 1800 }]);
});

const fileEditor = (path: string) => (
  <DaemonCapabilities.Provider value={['canonical_document_paths']}>
    <FileEditor
      path={path}
      cwd="/repo"
      host={null}
      active
      openDocument={() => {}}
      renamed={() => {}}
      dirtyChanged={() => {}}
      commands={{ current: null }}
      viewActions={null}
    />
  </DaemonCapabilities.Provider>
);
const mount = async (view: ReactNode) => {
  await act(async () => root.render(view));
  await paint();
};

it('brings a Markdown file preview and an HTML one back to their places', async () => {
  const content: Record<string, string> = { '/repo/a.md': markdown(40), '/repo/a.html': HTML };
  const opened = vi.mocked(invoke).getMockImplementation()!;
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const { path } = (args ?? {}) as { path: string };
    if (command === 'watch_document') return { path, content: content[path], hash: path };
    return opened(command, args);
  });
  await mount(fileEditor('/repo/a.md'));
  await scrollTo(container.querySelector<HTMLElement>('.file-preview')!, 2000);
  await mount(null);
  await mount(fileEditor('/repo/a.md'));
  expect(container.querySelector('.file-preview')!.scrollTop).toBe(2000);
  await mount(null);

  await mount(fileEditor('/repo/a.html'));
  await act(async () =>
    deliverPagePreview({ kind: 'scroll', session: `session-${sessions}`, top: 700 }),
  );
  await mount(null);
  await mount(fileEditor('/repo/a.html'));
  expect(await loadFrame()).toEqual([{ type: 'river-pilot.scroll', top: 700 }]);
});

it('brings a reply in the reader back to its place', async () => {
  setReaderDocument({
    threadId: 'reading',
    itemId: 'reply',
    title: 'Reply',
    text: markdown(40),
    host: null,
  });
  const reader = (
    <DocumentReader
      threadId="reading"
      itemId="reply"
      fallbackTitle="Reply"
      openDocument={() => {}}
    />
  );
  await mount(reader);
  await scrollTo(container.querySelector<HTMLElement>('.reader-preview')!, 2000);
  await mount(null);
  await mount(reader);
  expect(container.querySelector('.reader-preview')!.scrollTop).toBe(2000);
});
