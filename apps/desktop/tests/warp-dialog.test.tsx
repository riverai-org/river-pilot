// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as backendAct } from '../src/api';
import { WarpDialog, WARP_COLORS } from '../src/WarpDialog';
import type { Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(async () => ({})) }));
const thread = { id: 'source', title: 'Existing thread title' } as Thread;
const close = vi.fn();
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const name = () => container.querySelector<HTMLInputElement>('input:not([type="radio"])')!;
const submit = () => container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
const radio = (label: string) =>
  container.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!;
function type(value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(name(), value);
    name().dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function save() {
  await act(async () => container.querySelector('form')!.requestSubmit());
}

it('asks for a name before creating anything and saves the chosen color in one action', async () => {
  act(() => root.render(<WarpDialog target={{ thread }} warps={[]} close={close} />));
  expect(name().value).toBe('');
  expect(submit().disabled).toBe(true);
  expect(backendAct).not.toHaveBeenCalled();
  type('  ');
  await save();
  expect(backendAct).not.toHaveBeenCalled();
  type('  Release work  ');
  act(() => radio('Purple').click());
  await save();
  expect(backendAct).toHaveBeenCalledExactlyOnceWith({
    action: 'create_warp',
    name: 'Release work',
    threads: [thread.id],
    color: WARP_COLORS.indexOf('Purple'),
  });
  expect(close).toHaveBeenCalledOnce();
});

it('prefers an unused default color and lets existing warps select any swatch', async () => {
  const warp = { id: 'warp', name: 'Existing warp', color: 0 };
  act(() => root.render(<WarpDialog target={{ thread }} warps={[warp]} close={close} />));
  expect(radio('Green').checked).toBe(true);
  act(() => root.render(<WarpDialog key="edit" target={{ warp }} warps={[warp]} close={close} />));
  expect(name().value).toBe(warp.name);
  expect(radio('Blue').checked).toBe(true);
  act(() => radio('Pink').click());
  await save();
  expect(backendAct).toHaveBeenCalledWith({
    action: 'update_warp',
    warp: warp.id,
    name: warp.name,
    color: WARP_COLORS.indexOf('Pink'),
  });
});

it('sends a token budget only when it changed, and an emptied one takes it away', async () => {
  const warp = { id: 'warp', name: 'Night shift', color: 0, budget: { limit: 5000, used: 1200 } };
  const field = () => container.querySelector<HTMLInputElement>('.warp-budget input')!;
  const fill = (value: string) =>
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        field(),
        value,
      );
      field().dispatchEvent(new Event('input', { bubbles: true }));
    });
  const sent = { action: 'update_warp', warp: warp.id, name: warp.name, color: 0 };
  act(() => root.render(<WarpDialog target={{ warp }} warps={[warp]} close={close} />));
  expect(field().value).toBe('5000');
  expect(container.textContent).toContain('1,200 used');
  await save();
  expect(backendAct).toHaveBeenLastCalledWith(sent);
  fill('9000');
  await save();
  expect(backendAct).toHaveBeenLastCalledWith({ ...sent, tokenBudget: 9000 });
  fill('');
  await save();
  expect(backendAct).toHaveBeenLastCalledWith({ ...sent, tokenBudget: 0 });
});

it('blocks duplicate submission and cancellation while saving, and preserves failed input for retry', async () => {
  let reject!: (error: Error) => void;
  vi.mocked(backendAct).mockImplementationOnce(
    () =>
      new Promise((_resolve, failed) => {
        reject = failed;
      }),
  );
  act(() => root.render(<WarpDialog target={{ thread }} warps={[]} close={close} />));
  type('Keep my name');
  act(() => radio('Red').click());
  await save();
  expect(container.querySelector('dialog')?.getAttribute('aria-busy')).toBe('true');
  expect(submit().disabled).toBe(true);
  expect(container.querySelector('fieldset')?.disabled).toBe(true);
  await save();
  act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    container.querySelector('dialog')!.dispatchEvent(new Event('cancel', { cancelable: true }));
  });
  expect(close).not.toHaveBeenCalled();
  expect(backendAct).toHaveBeenCalledOnce();
  await act(async () => reject(new Error('Save failed')));
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('Save failed');
  expect(name().value).toBe('Keep my name');
  expect(radio('Red').checked).toBe(true);
  expect(submit().disabled).toBe(false);
  await save();
  expect(backendAct).toHaveBeenCalledTimes(2);
  expect(close).toHaveBeenCalledOnce();
});

it('cancels without creating or renaming anything', () => {
  act(() => root.render(<WarpDialog target={{ thread }} warps={[]} close={close} />));
  type('Discard me');
  act(() => window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })));
  expect(close).toHaveBeenCalledOnce();
  expect(backendAct).not.toHaveBeenCalled();
});
