import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn(async (command: string) => {
    void command;
  }),
  handlers: new Map<string, () => void>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: tauri.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: () => void) => {
    tauri.handlers.set(event, handler);
    return () => tauri.handlers.delete(event);
  }),
}));

import { listenForReload } from '../src/reload';
import { clearDebugErrors, debugErrors } from '../src/report';

/** What the window asked of the host, in order. */
function commands() {
  return tauri.invoke.mock.calls.map(([command]) => command);
}

async function askToReload() {
  tauri.handlers.get('river-pilot-reload')!();
  await new Promise((resolve) => setTimeout(resolve, 0));
}

beforeEach(() => {
  tauri.invoke.mockClear();
  tauri.handlers.clear();
  clearDebugErrors();
});

afterEach(() => {
  vi.restoreAllMocks();
});

it('tells the host it heard Reload Window, then reloads once drafts are saved', async () => {
  let finish = () => {};
  const flush = vi.fn(() => new Promise<void>((resolve) => (finish = resolve)));
  const reload = vi.fn();
  await listenForReload(reload, flush);
  await askToReload();
  expect(commands()).toEqual(['reload_heard']);
  expect(reload).not.toHaveBeenCalled();
  finish();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(reload).toHaveBeenCalledOnce();
  expect(commands()).toEqual(['reload_heard']);
});

it('stays, reports, and hands a failed save back to the host to ask about', async () => {
  const flush = vi.fn(async () => {
    throw new Error('disk full');
  });
  const reload = vi.fn();
  await listenForReload(reload, flush);
  await askToReload();
  expect(reload).not.toHaveBeenCalled();
  expect(commands()).toEqual(['reload_heard', 'reload_save_failed']);
  expect(debugErrors().at(-1)).toContain('disk full');
});
