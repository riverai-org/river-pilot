// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { OrphanDrafts } from '../src/OrphanDrafts';
import { setComposeHosts } from '../src/composerDrafts';
import { DraftRecovery } from '../src/hooks';
import { loadOutbox } from '../src/outbox';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('lists a refused answer with its reason and dismisses it without its question card', async () => {
  setComposeHosts(['local']);
  loadOutbox(
    [],
    [
      {
        id: 'refused',
        host: 'local',
        threadId: 'gone',
        question: 'q1',
        answers: { q1: { selected: ['Canary first'], text: 'then widen' } },
        createdAt: '2026-11-03T04:00:00Z',
        failed: 'Question not found in this thread',
      },
      {
        id: 'delivering',
        host: 'local',
        threadId: 'thread',
        question: 'q2',
        answers: { q2: { selected: [], text: 'still on its way' } },
        createdAt: '2026-11-03T04:00:01Z',
      },
    ],
  );
  await act(async () =>
    root.render(
      <DraftRecovery.Provider
        value={{ threadIds: new Set(['thread']), restore: vi.fn(async () => {}) }}
      >
        <OrphanDrafts fail={fail} />
      </DraftRecovery.Provider>,
    ),
  );
  const cards = [...container.querySelectorAll('[aria-label="Unsent answer"]')];
  expect(cards).toHaveLength(1);
  expect(cards[0].textContent).toContain('Canary first · then widen');
  expect(cards[0].textContent).toContain('Answer not recorded: Question not found in this thread');
  expect(cards[0].textContent).not.toContain('Restore');
  const dismiss = [...cards[0].querySelectorAll('button')].find(
    (button) => button.textContent === 'Dismiss',
  )!;
  await act(async () => dismiss.click());
  expect(invoke).toHaveBeenCalledWith('compose_dismiss_answer', { id: 'refused' });
  expect(fail).not.toHaveBeenCalled();
});
