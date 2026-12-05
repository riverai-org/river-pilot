// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { PlanIndex } from '../src/planStore';
import type { Artifact, NeedsHuman, Thread } from '../src/types';

const workflow = vi.fn(async () => ({}));
const dispatch = vi.fn(async () => ({}));
vi.mock('../src/api', async () => {
  const { isLinkError, LinkError } = await import('../src/linkError');
  return {
    workflow: (...args: unknown[]) => workflow(...(args as [])),
    act: (...args: unknown[]) => dispatch(...(args as [])),
    isLinkError,
    LinkError,
  };
});

const { PlanList, planStage } = await import('../src/PlanList');

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let root: Root;
let container: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  workflow.mockClear();
  dispatch.mockClear();
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const thread = (id: string, title: string, status = 'idle') =>
  ({ id, title, status, warp: null }) as unknown as Thread;

const plan = (id: string, threadId: string, extra: Partial<Artifact> = {}): Artifact => ({
  id,
  threadId,
  kind: 'plan',
  title: `Plan ${id}`,
  summary: '',
  text: '# Plan',
  revision: 2,
  at: '2026-11-04T03:00:00Z',
  state: 'active',
  ...extra,
});

function menuItem(plan: string, action: string) {
  act(() =>
    container.querySelector<HTMLButtonElement>(`button[aria-label="Actions for ${plan}"]`)!.click(),
  );
  return Array.from(document.querySelectorAll<HTMLButtonElement>('[role=menuitem]')).find(
    (item) => item.textContent === action,
  )!;
}

it('derives a plan stage from completion, Build, and the owner', () => {
  expect(planStage(plan('a', 't'))).toBe('Planning');
  expect(planStage(plan('a', 't', { builtRevision: 2 }))).toBe('Approved');
  expect(planStage(plan('a', 't', { builtRevision: 1 }))).toBe('Planning');
  const built = plan('a', 't', { builtRevision: 2, buildRequest: 'build' });
  expect(planStage(built, { status: 'running', requestId: 'build' })).toBe('Building');
  expect(planStage(built, { status: 'running', requestId: 'comment' })).toBe('Approved');
  expect(
    planStage(built, { status: 'running', requestId: 'build', peerOnly: true }),
    'a peer-only wake keeps the finished build request id but is not the build',
  ).toBe('Approved');
  expect(planStage({ ...built, revision: 3 }, { status: 'running', requestId: 'comment' })).toBe(
    'Planning',
  );
  expect(planStage(plan('a', 't', { state: 'completed', builtRevision: 2 }))).toBe('Done');
});

it('lists every thread’s plans with review controls in a thread acting for the user', async () => {
  const index: PlanIndex = {
    threads: [
      thread('chief', 'Chief of Staff'),
      thread('poller', 'Poller batching'),
      { ...thread('vitest', 'Vitest workers', 'running'), requestId: 'build-p2' },
      thread('trees', 'Agent worktrees'),
    ],
    plans: [
      plan('p1', 'poller'),
      plan('p2', 'vitest', { builtRevision: 2, buildRequest: 'build-p2' }),
      plan('p3', 'trees', { builtRevision: 2 }),
    ],
    warps: [],
  };
  const needs = [
    { id: 'n', threadId: 'poller', kind: 'question', dismissed: false },
  ] as unknown as NeedsHuman[];
  const selectThread = vi.fn();
  act(() =>
    root.render(
      <PlanList
        index={index}
        error=""
        retry={() => {}}
        threadId="chief"
        open={() => {}}
        create={() => {}}
        delegate
        needs={needs}
        selectThread={selectThread}
      />,
    ),
  );
  const text = container.textContent ?? '';
  for (const title of ['Poller batching', 'Vitest workers', 'Agent worktrees']) {
    expect(container.querySelector(`.plan-file-title[title^="${title}"]`)).not.toBeNull();
  }
  expect(text).toContain('Planning');
  expect(text).toContain('Building');
  expect(text).toContain('Approved');
  expect(text).toContain('1 open question');

  expect(menuItem('Plan p2', 'Move to Trash').getAttribute('aria-disabled')).toBe('true');
  const trash = menuItem('Plan p1', 'Move to Trash');
  await act(async () => trash.click());
  expect(workflow).toHaveBeenCalledWith('poller', 'trash_plan', { id: 'p1', revision: 2 });

  const owner = menuItem('Plan p3', 'Open Agent worktrees');
  act(() => owner.click());
  expect(selectThread).toHaveBeenCalledWith('trees');

  const comment = menuItem('Plan p3', 'Comment…');
  act(() => comment.click());
  const area = container.querySelector<HTMLTextAreaElement>(
    'textarea[aria-label="Revision request for Plan p3"]',
  )!;
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    setter.call(area, 'Split the worktree errors from setup.');
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => container.querySelector<HTMLFormElement>('.plan-comment')!.requestSubmit());
  expect(dispatch).toHaveBeenCalledWith(
    expect.objectContaining({ action: 'send', id: 'trees', delivery: 'queue' }),
  );
  expect((dispatch.mock.calls[0] as unknown as [{ prompt: string }])[0].prompt).toContain(
    'Split the worktree errors from setup.',
  );
});

it('keeps each plan’s comment draft with that plan', async () => {
  const index: PlanIndex = {
    threads: [thread('chief', 'Chief of Staff'), thread('a', 'Owner A'), thread('b', 'Owner B')],
    plans: [plan('pa', 'a'), plan('pb', 'b')],
    warps: [],
  };
  act(() =>
    root.render(
      <PlanList
        index={index}
        error=""
        retry={() => {}}
        threadId="chief"
        open={() => {}}
        create={() => {}}
        delegate
      />,
    ),
  );
  const comment = (plan: string) => {
    const item = menuItem(plan, 'Comment…');
    act(() => item.click());
  };
  const type = (text: string) => {
    const area = container.querySelector<HTMLTextAreaElement>('.plan-comment textarea')!;
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    act(() => {
      setter.call(area, text);
      area.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };
  comment('Plan pa');
  type('For A only.');
  comment('Plan pb');
  expect(container.querySelector<HTMLTextAreaElement>('.plan-comment textarea')!.value).toBe('');
  type('For B.');
  await act(async () => container.querySelector<HTMLFormElement>('.plan-comment')!.requestSubmit());
  expect(dispatch).toHaveBeenCalledTimes(1);
  const sent = (dispatch.mock.calls[0] as unknown as [{ id: string; prompt: string }])[0];
  expect(sent.id).toBe('b');
  expect(sent.prompt).toContain('For B.');
  expect(sent.prompt).not.toContain('For A only.');
  comment('Plan pa');
  expect(container.querySelector<HTMLTextAreaElement>('.plan-comment textarea')!.value).toBe(
    'For A only.',
  );
});
