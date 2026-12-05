// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as backendAct } from '../src/api';
import { RememberDialog } from '../src/RememberDialog';
import type { Action, Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn() }));

let container: HTMLDivElement;
let root: Root;
const close = vi.fn();
const thread: Thread = {
  id: 'support',
  title: 'Acme API support',
  cwd: '/code/acme-api',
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

/** The core's answers: a preview of what the thread sees, and every change accepted. */
function answer() {
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action === 'memory' && action.op.op === 'preview')
      return {
        thread: thread.id,
        participation: { consume: true, capture: true },
        chosen: null,
        context: { repo: '/code/acme-api/.git', warp: 'w1' },
        layer: '',
        lines: 0,
        bytes: 0,
        overTarget: false,
        injected: [],
        consumed: false,
      };
    return {};
  });
}

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

function field(label: string) {
  const found = [...container.querySelectorAll('label')]
    .find((element) => element.textContent?.startsWith(label))
    ?.querySelector('input, textarea, select');
  if (!found) throw new Error(`no field ${label}`);
  return found as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement;
}

function type(element: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value')!.set!;
  act(() => {
    setter.call(element, value);
    element.dispatchEvent(
      new Event(element instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }),
    );
  });
}

function button(text: string) {
  const found = [...container.querySelectorAll('button')].find(
    (element) => element.textContent === text,
  );
  if (!found) throw new Error(`no button ${text}`);
  return found;
}

const flush = () => act(async () => {});

it('remembers the chosen words with the message they came from and the scope the thread offers', async () => {
  answer();
  await act(async () =>
    root.render(
      <RememberDialog
        threadId="support"
        itemId="m1"
        text="  Use the LLM gateway, not OpenRouter, for evals.  "
        close={close}
      />,
    ),
  );
  await flush();
  expect(field('What to remember').value).toBe('Use the LLM gateway, not OpenRouter, for evals.');
  const scope = field('Applies') as HTMLSelectElement;
  expect([...scope.options].map((option) => option.value)).toEqual([
    'global',
    'repo:/code/acme-api/.git',
    'warp:w1',
  ]);
  type(scope, 'repo:/code/acme-api/.git');
  type(field('What to remember'), 'Use the LLM gateway for evals.');
  await act(async () => container.querySelector('form')!.requestSubmit());
  expect(backendAct).toHaveBeenCalledWith({
    action: 'memory',
    op: {
      op: 'approve',
      request: expect.stringMatching(/^[0-9a-f-]{36}$/),
      sourceThread: 'support',
      sourceItem: 'm1',
      text: 'Use the LLM gateway for evals.',
      scope: 'repo:/code/acme-api/.git',
      kind: 'rule',
    },
  });
  expect(close).toHaveBeenCalled();
});

it('shows a refused memory in the dialog rather than closing it', async () => {
  answer();
  vi.mocked(backendAct).mockImplementationOnce(async () => ({}));
  await act(async () =>
    root.render(<RememberDialog threadId="support" itemId="m1" text="words" close={close} />),
  );
  await flush();
  vi.mocked(backendAct).mockRejectedValueOnce(new Error('turn memory on in Settings'));
  await act(async () => container.querySelector('form')!.requestSubmit());
  expect(container.querySelector('[role="alert"]')!.textContent).toContain('Settings');
  expect(close).not.toHaveBeenCalled();
});

it('a remembering retried for the same words carries the same request id', async () => {
  let fail = true;
  const approvals: Action[] = [];
  vi.mocked(backendAct).mockImplementation(async (action: Action) => {
    if (action.action === 'memory' && action.op.op === 'approve') {
      approvals.push(action);
      if (fail) {
        fail = false;
        throw new Error('the window went away');
      }
    }
    return {};
  });
  await act(async () =>
    root.render(<RememberDialog threadId="support" itemId="m1" text="words" close={close} />),
  );
  await act(async () => container.querySelector('form')!.requestSubmit());
  await flush();
  expect(close).not.toHaveBeenCalled();
  await act(async () => container.querySelector('form')!.requestSubmit());
  await flush();
  expect(approvals).toHaveLength(2);
  const ids = approvals.map((action) => (action as { op: { request?: string } }).op.request);
  expect(ids[0]).toMatch(/^[0-9a-f-]{36}$/);
  expect(ids[1]).toBe(ids[0]);
  expect(close).toHaveBeenCalled();
});

it('a memory saved over the ceiling says so instead of promising the next call', async () => {
  answer();
  await act(async () =>
    root.render(<RememberDialog threadId="support" itemId="m1" text="words" close={close} />),
  );
  await flush();
  vi.mocked(backendAct).mockResolvedValueOnce({ id: 'n1', status: 'pending' });
  await act(async () => container.querySelector('form')!.requestSubmit());
  expect(close).not.toHaveBeenCalled();
  expect(container.querySelector('[role="status"]')!.textContent).toContain('pending');
  await act(async () => button('OK').click());
  expect(close).toHaveBeenCalled();
});
