// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act, createRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { PlanPane } from '../src/PlanPane';
import { PlanStrip } from '../src/PlanStrip';
import type { EditorCommands } from '../src/editorCommands';
import type { Artifact, Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return { workflow: vi.fn(async () => undefined), act: vi.fn(), isLinkError, LinkError };
});
vi.mock('../src/PlanEditor', () => ({
  default: () => <div className="plan-editor live" />,
}));

// The window's stylesheets in the order `mount.tsx` loads them: a later file
// wins a tie, which is how the composer's plan strip once restyled the plan's
// own task list.
const source = `${import.meta.dirname}/../src`;
const stylesheets = [
  ...readFileSync(`${source}/mount.tsx`, 'utf8').matchAll(/^import '\.\/([\w.-]+\.css)';$/gm),
]
  .map(([, file]) => readFileSync(`${source}/${file}`, 'utf8'))
  .join('\n');

const plan: Artifact = {
  id: 'p1',
  threadId: 'owner',
  kind: 'plan',
  state: 'active',
  title: 'Aligned tasks',
  summary: 'Keep the tasks in the reading column.',
  text: '# Aligned tasks',
  revision: 1,
  at: '2026-12-07T00:00:00Z',
  todos: Array.from({ length: 6 }, (_, index) => ({
    id: `t${index}`,
    content: `Step ${index + 1}`,
    status: index === 0 ? 'completed' : 'pending',
  })),
};

let style: HTMLStyleElement;
let container: HTMLDivElement;
let root: Root;
beforeAll(() => {
  style = document.createElement('style');
  style.textContent = stylesheets;
  document.head.append(style);
});
afterAll(() => style.remove());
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

it.each(['preview', 'live'])(
  "keeps a plan's %s task list in the document's reading column, unclipped",
  async (mode) => {
    if (mode === 'live') localStorage.setItem('river-pilot-plan-draft-owner-p1-view', mode);
    await act(async () =>
      root.render(
        <PlanPane
          plan={plan}
          thread={{ id: 'owner', cwd: '/repo', status: 'idle' } as Thread}
          commands={createRef<EditorCommands>()}
          viewActions={null}
          view={() => {}}
          saved={() => {}}
          trashed={() => {}}
          changed={() => {}}
          openPalette={() => {}}
        />,
      ),
    );
    const tasks = container.querySelector<HTMLElement>('.document-body > .plan-tasks')!;
    const prose = tasks.parentElement!.querySelector(':scope > .plan-overview')!;
    const column = (element: Element) => {
      const style = getComputedStyle(element);
      return {
        maxWidth: style.maxWidth,
        marginLeft: style.marginLeft,
        marginRight: style.marginRight,
        paddingLeft: style.paddingLeft,
        paddingRight: style.paddingRight,
      };
    };
    expect(column(tasks)).toEqual(column(prose));
    expect(column(tasks)).toMatchObject({ marginLeft: 'auto', marginRight: 'auto' });
    const style = getComputedStyle(tasks);
    expect(style.marginTop).toBe('24px');
    // The document scrolls; its task list does not scroll inside it.
    expect(style.maxHeight).toMatch(/^(none|)$/);
    expect(style.overflowY).toMatch(/^(visible|)$/);
  },
);

it("leaves the composer's plan strip its own short, scrolling task list", async () => {
  await act(async () => root.render(<PlanStrip artifacts={[plan]} open={() => {}} />));
  const list = container.querySelector<HTMLElement>('.plan-strip ol')!;
  expect(list.querySelectorAll('li')).toHaveLength(6);
  const style = getComputedStyle(list);
  expect(style.maxHeight).toBe('168px');
  expect(style.overflowY).toBe('auto');
  expect(style.paddingLeft).toBe('12px');
  expect(style.paddingRight).toBe('12px');
});
