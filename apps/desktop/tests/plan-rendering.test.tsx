// @vitest-environment jsdom
import { act, createRef, Profiler } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { Markdown } from '../src/Markdown';
import { parseMarkdownTree } from '../src/markdownTree';
import { parseDocumentMarkdown } from '../src/markdownParser';
import { workflow } from '../src/api';
import { PlanPane } from '../src/PlanPane';
import { FileThread } from '../src/hooks';
import { report } from '../src/report';
import type { Artifact, Thread } from '../src/types';
import type { EditorCommands } from '../src/editorCommands';
import { planText } from './long-plan';

const markdown = vi.hoisted(() => ({ parses: 0 }));
vi.mock('../src/markdownCache', async (original) => {
  const actual = await original<typeof import('../src/markdownCache')>();
  return {
    ...actual,
    parseChatMarkdown: (
      text: Parameters<typeof actual.parseChatMarkdown>[0],
      options?: Parameters<typeof actual.parseChatMarkdown>[1],
    ) => {
      const before = actual.getMarkdownCacheStats().misses;
      const tree = actual.parseChatMarkdown(text, options);
      if (actual.getMarkdownCacheStats().misses > before) markdown.parses++;
      return tree;
    },
  };
});

vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: () => undefined,
  parseDocumentMarkdown: vi.fn(async (text: string, active: () => boolean) => {
    if (!active()) return;
    markdown.parses++;
    return parseMarkdownTree(text);
  }),
}));

vi.mock('../src/api', () => ({ workflow: vi.fn() }));
vi.mock('../src/report', async (original) => ({
  ...(await original<typeof import('../src/report')>()),
  report: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, { cwd, path }: { cwd: string; path: string }) =>
    command === 'classify_path'
      ? { path: `${cwd}/${path}`, kind: 'file' }
      : { url: `data:image/png;base64,${btoa(cwd)}` },
  ),
}));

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
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  markdown.parses = 0;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('reuses plan Markdown across metadata and task updates while keeping links current', async () => {
  // What it proves is counted (parses, the heading kept, the links), not
  // timed, and holds for any length: ten steps, not the benchmark's eighty.
  const steps = 10;
  const text = planText(steps);
  const plan: Artifact = {
    id: 'plan',
    threadId: 'thread',
    kind: 'plan',
    title: 'Rendering plan',
    summary: 'Measure plan refreshes',
    text,
    revision: 1,
    state: 'active',
    at: '2026-10-12T12:00:00Z',
    todos: [{ id: 'measure', content: 'Measure rendering', status: 'pending' }],
  };
  const commands = createRef<EditorCommands>();
  const view = vi.fn();
  const durations: number[] = [];
  const render = (artifact: Artifact, refresh: number) =>
    act(async () =>
      root.render(
        <Profiler id="plan" onRender={(_id, _phase, duration) => durations.push(duration)}>
          <PlanPane
            plan={artifact}
            thread={{ id: 'thread', cwd: '/repo', status: 'running' } as Thread}
            commands={commands}
            viewActions={null}
            view={(path) => view(refresh, path)}
            saved={() => {}}
            trashed={() => {}}
            changed={() => {}}
            openPalette={() => {}}
          />
        </Profiler>,
      ),
    );
  await render(plan, 0);
  await act(async () => vi.dynamicImportSettled());
  const heading = container.querySelector('h2');
  durations.length = 0;
  markdown.parses = 0;
  for (let refresh = 1; refresh <= 12; refresh++) await render({ ...plan }, refresh);
  const metadataParses = markdown.parses;
  const sorted = [...durations].sort((a, b) => a - b);
  console.info('plan metadata refresh (jsdom, real Markdown)', {
    bytes: text.length,
    samples: sorted.length,
    medianMs: sorted[Math.floor(sorted.length / 2)],
    p95Ms: sorted[Math.ceil(sorted.length * 0.95) - 1],
    parses: metadataParses,
  });
  await act(async () => container.querySelector<HTMLAnchorElement>('a.file-reference')!.click());
  expect(view).toHaveBeenLastCalledWith(12, 'src/step-0.ts');
  const updated = {
    ...plan,
    revision: 2,
    todos: [{ ...plan.todos![0], status: 'completed' as const }],
  };
  await render(updated, 13);
  expect(container.querySelector<HTMLInputElement>('.plan-task input')?.checked).toBe(true);
  expect(container.querySelector('h2')).toBe(heading);
  const taskParses = markdown.parses;
  await render({ ...updated, revision: 3, text: `${text}\n## New step\n` }, 14);
  expect(container.querySelectorAll('h2')).toHaveLength(steps + 1);
  expect(metadataParses).toBe(0);
  expect(taskParses).toBe(0);
  expect(markdown.parses).toBe(1);
});

it('cannot approve a newer revision while its preview is pending or failed', async () => {
  const commands = createRef<EditorCommands>();
  const plan: Artifact = {
    id: 'approval-plan',
    threadId: 'thread',
    kind: 'plan',
    title: 'Approval',
    summary: 'Review before building',
    text: '# Initial',
    revision: 1,
    state: 'active',
    at: '2026-10-12T12:00:00Z',
  };
  const render = (artifact: Artifact) =>
    act(async () =>
      root.render(
        <PlanPane
          plan={artifact}
          thread={{ id: 'thread', cwd: '/repo', status: 'idle' } as Thread}
          commands={commands}
          viewActions={null}
          view={() => {}}
          saved={() => {}}
          trashed={() => {}}
          changed={() => {}}
          openPalette={() => {}}
        />,
      ),
    );
  const build = () => commands.current!.actions!.find((action) => action.label === 'Build plan')!;
  await render(plan);
  expect(build().disabled).toBe(false);
  let reject!: (error: Error) => void;
  vi.mocked(parseDocumentMarkdown).mockImplementationOnce(
    () =>
      new Promise((_resolve, fail) => {
        reject = fail;
      }),
  );
  const latest = { ...plan, text: '# Updated\n\n## New scope', revision: 2 };
  await render(latest);
  expect(container.querySelector('h2')).toBeNull();
  expect(build().disabled).toBe(true);
  await act(async () => build().run());
  expect(workflow).not.toHaveBeenCalled();
  await act(async () => reject(new Error('Worker unavailable')));
  expect(build().disabled).toBe(true);
  await act(async () => build().run());
  expect(workflow).not.toHaveBeenCalled();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[role="alert"] button')!.click(),
  );
  expect(container.querySelector('h2')).not.toBeNull();
  expect(build().disabled).toBe(false);
  await act(async () => build().run());
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'build_plan', {
    id: plan.id,
    revision: 2,
  });
});

it('resolves images in the current workspace without reparsing unchanged Markdown', async () => {
  const text = '![Plan diagram](diagram.png)';
  await act(async () => root.render(<Markdown text={text} cwd="/first" />));
  const first = container.querySelector('img')!.src;
  const parses = markdown.parses;
  await act(async () => root.render(<Markdown text={text} cwd="/second" />));
  expect(invoke).toHaveBeenLastCalledWith('read_image', { path: 'diagram.png', cwd: '/second' });
  expect(container.querySelector('img')!.src).not.toBe(first);
  expect(markdown.parses).toBe(parses);
});

it("reports a plan link that does not open to the plan owner's agent, not the selected thread's", async () => {
  const plan: Artifact = {
    id: 'delegated',
    threadId: 'owner',
    kind: 'plan',
    title: 'Delegated plan',
    summary: '',
    text: 'Read [the notes](notes/gone.md) first.',
    revision: 1,
    state: 'active',
    at: '2026-10-12T12:00:00Z',
    todos: [],
  };
  await act(async () =>
    root.render(
      // The workspace pane shows the selected thread's files around a plan another thread owns.
      <FileThread value="selected">
        <PlanPane
          plan={plan}
          thread={{ id: 'owner', cwd: '/owner', status: 'idle' } as Thread}
          commands={createRef<EditorCommands>()}
          viewActions={null}
          view={() => {}}
          saved={() => {}}
          trashed={() => {}}
          changed={() => {}}
          openPalette={() => {}}
        />
      </FileThread>,
    ),
  );
  await act(async () => vi.dynamicImportSettled());
  vi.mocked(invoke).mockResolvedValueOnce({ path: '/owner/notes/gone.md', kind: 'missing' });
  await act(async () => container.querySelector<HTMLAnchorElement>('a.file-reference')!.click());
  expect(report).toHaveBeenCalledExactlyOnceWith(
    expect.stringContaining('/owner/notes/gone.md'),
    'owner',
  );
});
