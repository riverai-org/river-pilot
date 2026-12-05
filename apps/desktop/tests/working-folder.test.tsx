// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { open } from '@tauri-apps/plugin-dialog';
import { act as action } from '../src/api';
import { WorkingFolder } from '../src/WorkingFolder';

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }));
vi.mock('../src/api', () => ({ act: vi.fn() }));

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('saves the folder picked on first run, which offers the picker alone', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  try {
    await act(async () => root.render(<WorkingFolder current="" firstRun />));
    const pick = container.querySelector<HTMLButtonElement>('button[type="button"]')!;
    // The picker waits to be chosen: it does not take the focus, and wears no ring.
    expect(document.activeElement).toBe(document.body);
    // Setup asks for the folder in the system's own dialog: no path to type.
    expect(container.querySelector('input')).toBeNull();
    expect(container.querySelector('button[type="submit"]')).toBeNull();
    vi.mocked(open).mockResolvedValueOnce(null);
    await act(async () => pick.click());
    expect(action).not.toHaveBeenCalled();
    vi.mocked(open).mockResolvedValueOnce('/chosen/project');
    vi.mocked(action).mockRejectedValueOnce(new Error('Folder is unavailable'));
    await act(async () => pick.click());
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { defaultWorkspace: '/chosen/project' },
    });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      'Folder is unavailable',
    );
    vi.mocked(open).mockResolvedValueOnce('/chosen/project');
    vi.mocked(action).mockResolvedValueOnce(null);
    await act(async () => pick.click());
    expect(action).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[role="alert"]')).toBeNull();
    // The folder, once saved, is shown, and the picker changes it.
    expect(container.querySelector('.chosen-folder')).toBeNull();
    await act(async () =>
      root.render(<WorkingFolder current="/chosen/project" chosen="/chosen/project" firstRun />),
    );
    expect(container.querySelector('.chosen-folder')!.textContent).toBe('/chosen/project');
    expect(pick.textContent).toBe('Choose another folder…');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it('saves settings on blur and retries invalid paths without a Save button', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  try {
    await act(async () => root.render(<WorkingFolder current="/original" />));
    const input = container.querySelector('input')!;
    expect(container.querySelector('button[type="submit"]')).toBeNull();
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(action).not.toHaveBeenCalled();
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        input,
        '/next',
      );
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(action).not.toHaveBeenCalled();
    vi.mocked(action).mockRejectedValueOnce(new Error('Folder is unavailable'));
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { defaultWorkspace: '/next' },
    });
    expect(input.value).toBe('/next');
    expect(input.disabled).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      'Folder is unavailable',
    );
    vi.mocked(action).mockResolvedValueOnce(null);
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(action).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[role="alert"]')).toBeNull();
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(action).toHaveBeenCalledTimes(2);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it('saves folder-picker selections immediately in settings, but not cancelled selections', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  try {
    await act(async () => root.render(<WorkingFolder current="/original" />));
    const choose = container.querySelector('button')!;
    vi.mocked(open).mockResolvedValueOnce(null);
    await act(async () => choose.click());
    expect(action).not.toHaveBeenCalled();
    vi.mocked(open).mockResolvedValueOnce('/picked');
    await act(async () => choose.click());
    expect(container.querySelector('input')!.value).toBe('/picked');
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { defaultWorkspace: '/picked' },
    });
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
