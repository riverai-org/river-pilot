// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DeleteDialog, DeleteMenuItem, deletable } from '../src/DeleteDialog';
import { DaemonCapabilities } from '../src/hooks';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn(), workflow: vi.fn() }));

let container: HTMLDivElement;
let root: Root;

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
});

const button = (name: string) => {
  const found = [...container.querySelectorAll('button')].find((b) => b.textContent === name);
  if (!found) throw new Error(`no ${name} button`);
  return found;
};

const thread = {
  id: '0f1e2d3c-4b5a-4987-8a6b-5c4d3e2f1a0b',
  title: 'Old fork',
  cwd: '/repo/worktree',
  lastUsedAt: '2026-11-01T10:00:00.000Z',
};

it('offers Delete only on a retired top-level thread whose owner runs delete_thread', () => {
  expect(deletable({ placement: 'retired' }, true)).toBe(true);
  expect(deletable({ placement: 'active' }, true)).toBe(false);
  expect(deletable({ placement: 'backlog' }, true)).toBe(false);
  expect(deletable({ placement: 'retired', parent: 'p' }, true)).toBe(false);
  expect(deletable({ placement: 'retired', deleted: true }, true)).toBe(false);
  expect(deletable({ placement: 'retired' }, false)).toBe(false);
});

it('the menu item shows for a retired thread and asks for the dialog', () => {
  const request = vi.fn();
  const render = (placement: 'active' | 'retired', capabilities: string[]) =>
    act(() =>
      root.render(
        <DaemonCapabilities value={capabilities}>
          <DeleteMenuItem thread={{ id: thread.id, placement }} request={request} />
        </DaemonCapabilities>,
      ),
    );
  render('active', ['delete_thread']);
  expect(container.textContent).toBe('');
  render('retired', []);
  expect(container.textContent).toBe('');
  render('retired', ['delete_thread']);
  act(() => button('Delete…').click());
  expect(request).toHaveBeenCalledExactlyOnceWith(thread.id);
});

it('says the delete is permanent, and Cancel and Escape delete nothing', () => {
  const remove = vi.fn().mockResolvedValue(null);
  const close = vi.fn();
  act(() => root.render(<DeleteDialog thread={thread} remove={remove} close={close} />));
  expect(HTMLDialogElement.prototype.showModal).toHaveBeenCalled();
  expect(container.textContent).toContain('Old fork');
  expect(container.textContent).toContain('0f1e2d3c');
  expect(container.textContent).toContain('/repo/worktree');
  expect(container.textContent).toContain('cannot be undone');
  act(() => button('Cancel').click());
  act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
  expect(close).toHaveBeenCalledTimes(2);
  expect(remove).not.toHaveBeenCalled();
});

it('Delete removes the thread and closes; a refusal stays inline', async () => {
  const remove = vi
    .fn()
    .mockRejectedValueOnce(new Error('Thread has 1 subthread; delete them first'))
    .mockResolvedValueOnce(null);
  const close = vi.fn();
  act(() => root.render(<DeleteDialog thread={thread} remove={remove} close={close} />));
  await act(async () => button('Delete').click());
  expect(remove).toHaveBeenCalledWith(thread.id, expect.any(AbortSignal));
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('subthread');
  expect(close).not.toHaveBeenCalled();
  await act(async () => button('Delete').click());
  expect(close).toHaveBeenCalledOnce();
});
