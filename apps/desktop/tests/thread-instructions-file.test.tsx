// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { ThreadInstructions } from '../src/ThreadInstructions';
import type { Thread } from '../src/types';

vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(),
}));

let container: HTMLDivElement;
let root: Root;
const thread: Thread = {
  id: 'captain',
  title: 'Captain',
  cwd: '/code/repo',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: 'Old text rules',
  instructionsFile: 'roles/captain.md',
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

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

async function render(loaded: object) {
  vi.mocked(workflow).mockImplementation(async (_id, operation) =>
    operation === 'thread_instructions' ? loaded : {},
  );
  await act(async () => {
    root.render(<ThreadInstructions thread={thread} openDocument={() => {}} />);
  });
}

it('shows a file-backed thread its path and loaded contents without an editor', async () => {
  await render({
    file: 'roles/captain.md',
    path: '/code/repo/roles/captain.md',
    text: '# Captain\n\nShip what passes the keep rule.',
    error: null,
  });
  expect(workflow).toHaveBeenCalledWith('captain', 'thread_instructions');
  expect(container.querySelector('.instructions-file code')?.textContent).toBe(
    '/code/repo/roles/captain.md',
  );
  expect(container.querySelector('.instruction-preview h1')?.textContent).toBe('Captain');
  expect(container.querySelector('textarea')).toBeNull();
  expect(container.querySelector('[role="alert"]')).toBeNull();
  const button = [...container.querySelectorAll('button')].find(
    (element) => element.textContent === 'Use text instructions',
  );
  await act(async () => button?.click());
  expect(workflow).toHaveBeenCalledWith('captain', 'set_thread_instructions', {
    previous: 'Old text rules',
    previous_file: 'roles/captain.md',
    file: '',
  });
});

it('shows an unreadable instructions file as an error naming the path', async () => {
  const error =
    'Reading thread instructions file roles/captain.md (/code/repo/roles/captain.md): No such file';
  await render({
    file: 'roles/captain.md',
    path: '/code/repo/roles/captain.md',
    text: null,
    error,
  });
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(error);
  expect(container.querySelector('.instruction-preview')).toBeNull();
});
