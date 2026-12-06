// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { listen, type EventCallback } from '@tauri-apps/api/event';
import { PrepareError, bootstrap } from '../src/bootstrap';
import { quitAfterSaving, setQuitHandler } from '../src/quit';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
const events = new Map<string, EventCallback<unknown>>();

beforeEach(() => {
  events.clear();
  setQuitHandler(() => invoke('quit'));
  vi.mocked(listen).mockImplementation(async (event, callback) => {
    events.set(String(event), callback as EventCallback<unknown>);
    return () => {
      events.delete(String(event));
    };
  });
  document.body.innerHTML =
    '<div id="root"><p id="startup-message" role="status">Opening saved threads…</p></div>';
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  vi.stubGlobal('matchMedia', () => ({ matches: false }));
  vi.stubGlobal('performance', { mark: vi.fn(), now: () => 100 });
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    queueMicrotask(() => callback(100));
    return 1;
  });
});
afterEach(() => {
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('reveals and paints the shell before initialization, then mounts after the backend is ready', async () => {
  let release!: (value: number) => void;
  const gate = new Promise<number>((resolve) => {
    release = resolve;
  });
  const mount = vi.fn();
  localStorage.setItem('river-pilot-theme', 'dark');
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'frontend_ready') return 50;
    if (command === 'startup_migration') return null;
    expect(command).toBe('initialize');
    expect(performance.mark).toHaveBeenCalledWith('river-pilot-startup-painted', expect.anything());
    return gate;
  });
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  expect(invoke).toHaveBeenCalledWith('frontend_ready', { dark: true });
  expect(document.documentElement.dataset.theme).toBe('dark');
  expect(document.querySelector('[role="status"]')).not.toBeNull();
  expect(mount).not.toHaveBeenCalled();
  release(5000);
  await loading;
  expect(mount).toHaveBeenCalledOnce();
});

it('can quit while initialization is pending and after it fails', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  let fail!: (error: Error) => void;
  const gate = new Promise<number>((_resolve, reject) => {
    fail = reject;
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'frontend_ready') expect(events.has('river-pilot-quit')).toBe(true);
    return command === 'initialize' ? gate : 50;
  });
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  events.get('river-pilot-quit')!({ event: 'river-pilot-quit', id: 1, payload: null });
  expect(invoke).toHaveBeenCalledWith('quit');
  vi.mocked(invoke).mockClear();
  fail(new Error('connection unavailable'));
  await loading;
  expect(mount).not.toHaveBeenCalled();
  events.get('river-pilot-quit')!({ event: 'river-pilot-quit', id: 2, payload: null });
  expect(invoke).toHaveBeenCalledWith('quit');
});

it('hands the existing quit listener to draft protection before editing begins', async () => {
  const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.mocked(invoke).mockResolvedValue(50);
  let finishSave!: () => void;
  const pending = new Promise<void>((resolve) => {
    finishSave = resolve;
  });
  const failure = new Error('draft persistence failed');
  let broken = false;
  const flush = vi.fn(async () => {
    await pending;
    if (broken) throw failure;
  });
  const mount = () => {
    setQuitHandler(() =>
      quitAfterSaving(
        flush,
        async () => true,
        () => invoke('quit'),
      ),
    );
  };
  await bootstrap(async () => mount);
  expect(listen).toHaveBeenCalledOnce();
  events.get('river-pilot-quit')!({ event: 'river-pilot-quit', id: 1, payload: null });
  expect(flush).toHaveBeenCalledOnce();
  expect(invoke).not.toHaveBeenCalledWith('quit');
  broken = true;
  finishSave();
  await vi.waitFor(() => expect(errors).toHaveBeenCalledWith(expect.any(String), failure));
  expect(invoke).not.toHaveBeenCalledWith('quit');
  broken = false;
  events.get('river-pilot-quit')!({ event: 'river-pilot-quit', id: 2, payload: null });
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('quit'));
});

it('keeps initialization failures visible without mounting an unusable app', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const failure = new Error('Opening saved database: disk failure');
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') throw failure;
    return 50;
  });
  const mount = vi.fn();
  await bootstrap(async () => mount);
  expect(document.querySelector('[role="alert"]')?.textContent).toContain(failure.message);
  expect(mount).not.toHaveBeenCalled();
});

it('names a stalled initialization after its bounded wait', async () => {
  vi.useFakeTimers();
  vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'initialize' ? new Promise(() => {}) : 50,
  );
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(60_000);
  await loading;
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('60 seconds');
  expect(mount).not.toHaveBeenCalled();
});

it('shows the daemon moving the old store instead of failing, then mounts once it answers', async () => {
  vi.useFakeTimers();
  let release!: (value: number) => void;
  const gate = new Promise<number>((resolve) => {
    release = resolve;
  });
  let progress: object | null = {
    phase: 'copying',
    files_done: 1200,
    files_total: 290000,
    bytes_done: 4_000_000_000,
    bytes_total: 34_000_000_000,
    started_at: '2026-11-06T02:40:00Z',
  };
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') return gate;
    if (command === 'startup_migration') return progress;
    return 50;
  });
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(1_000);
  const message = document.getElementById('startup-message')!;
  expect(message.textContent).toContain('Moving your River Pilot data to its new location');
  expect(message.textContent).toContain('1,200 of 290,000 files · copying');
  expect(message.querySelector('progress')?.value).toBeCloseTo(4 / 34);
  await vi.advanceTimersByTimeAsync(90_000);
  expect(document.querySelector('[role="alert"]')).toBeNull();
  progress = null;
  release(5000);
  await vi.advanceTimersByTimeAsync(1_000);
  await loading;
  expect(mount).toHaveBeenCalledOnce();
});

it('waits on a daemon that is still starting instead of naming a stall, then mounts once it answers', async () => {
  vi.useFakeTimers();
  let release!: (value: number) => void;
  const gate = new Promise<number>((resolve) => {
    release = resolve;
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') return gate;
    if (command === 'startup_migration') return null;
    if (command === 'startup_daemon_starting') return true;
    return 50;
  });
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(150_000);
  expect(document.querySelector('[role="alert"]')).toBeNull();
  release(5000);
  await vi.advanceTimersByTimeAsync(1_000);
  await loading;
  expect(mount).toHaveBeenCalledOnce();
});

it('says what the starting daemon waits for, and keeps waiting with it', async () => {
  vi.useFakeTimers();
  let release!: (value: number) => void;
  const gate = new Promise<number>((resolve) => {
    release = resolve;
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') return gate;
    if (command === 'startup_migration') return null;
    if (command === 'startup_daemon_starting') return false;
    if (command === 'daemon_waiting')
      return 'Waiting for the previous River Pilot daemon (pid 4242) to exit';
    return 50;
  });
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(150_000);
  expect(document.querySelector('[role="alert"]')).toBeNull();
  expect(document.getElementById('startup-message')?.textContent).toBe(
    'Waiting for the previous River Pilot daemon (pid 4242) to exit',
  );
  release(5000);
  await vi.advanceTimersByTimeAsync(1_000);
  await loading;
  expect(mount).toHaveBeenCalledOnce();
});

it('names a stall once the daemon it waited on is no longer starting', async () => {
  vi.useFakeTimers();
  vi.spyOn(console, 'error').mockImplementation(() => {});
  let starting = true;
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') return new Promise(() => {});
    if (command === 'startup_migration') return null;
    if (command === 'startup_daemon_starting') return starting;
    return 50;
  });
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(150_000);
  expect(document.querySelector('[role="alert"]')).toBeNull();
  starting = false;
  await vi.advanceTimersByTimeAsync(61_000);
  await loading;
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('60 seconds');
  expect(mount).not.toHaveBeenCalled();
});

it('keeps a startup failure on screen when a progress answer arrives after it', async () => {
  vi.useFakeTimers();
  vi.spyOn(console, 'error').mockImplementation(() => {});
  let answer!: (value: object) => void;
  const late = new Promise<object>((resolve) => {
    answer = resolve;
  });
  let fail!: (error: Error) => void;
  const initialize = new Promise<number>((_resolve, reject) => {
    fail = reject;
  });
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') return initialize;
    if (command === 'startup_migration') return late;
    return 50;
  });
  const loading = bootstrap(async () => () => {});
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  await vi.advanceTimersByTimeAsync(1_000);
  fail(new Error('Opening saved database: disk failure'));
  await loading;
  answer({ phase: 'copying', files_done: 1, files_total: 2, bytes_done: 1, bytes_total: 2 });
  await vi.advanceTimersByTimeAsync(0);
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('disk failure');
});

function fileDrop() {
  const event = new Event('drop', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'dataTransfer', {
    value: { files: [new File(['x'], 'x.png')], types: ['Files'], dropEffect: 'none' },
  });
  document.getElementById('root')!.dispatchEvent(event);
  return event.defaultPrevented;
}

it('refuses file drops while the shell waits for initialization and after it fails', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  let fail!: (error: Error) => void;
  const gate = new Promise<number>((_resolve, reject) => {
    fail = reject;
  });
  vi.mocked(invoke).mockImplementation(async (command) => (command === 'initialize' ? gate : 50));
  const mount = vi.fn();
  const loading = bootstrap(async () => mount);
  expect(fileDrop()).toBe(true);
  await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('initialize'));
  expect(fileDrop()).toBe(true);
  fail(new Error('disk failure'));
  await loading;
  expect(mount).not.toHaveBeenCalled();
  expect(fileDrop()).toBe(true);
});

it('follows while the backend starts, as long as it takes, before the app loads', async () => {
  vi.useFakeTimers();
  let initialized!: (ready: number) => void;
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize')
      return new Promise<number>((resolve) => {
        initialized = resolve;
      });
    return command === 'startup_migration' || command === 'startup_daemon_starting' ? null : 50;
  });
  let finish!: () => void;
  let hold!: (on: boolean) => void;
  const follow = vi.fn(
    (holding: (on: boolean) => void) =>
      new Promise<void>((resolve) => {
        hold = holding;
        finish = resolve;
      }),
  );
  const mount = vi.fn();
  const load = vi.fn(async () => mount);
  const loading = bootstrap(load, follow);
  await vi.waitFor(() => expect(follow).toHaveBeenCalledOnce());
  // The backend starts meanwhile.
  expect(invoke).toHaveBeenCalledWith('initialize');
  expect(load).not.toHaveBeenCalled();
  // Far past the stall while it holds the screen: a deletion takes what it
  // takes.
  hold(true);
  await vi.advanceTimersByTimeAsync(5 * 60_000);
  expect(document.querySelector('[role="alert"]')).toBeNull();
  initialized(5000);
  finish();
  await loading;
  expect(load).toHaveBeenCalledOnce();
  expect(mount).toHaveBeenCalledOnce();
});

it('shows what following says went wrong, and claims nothing about the data', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.mocked(invoke).mockImplementation(async () => 50);
  const mount = vi.fn();
  await bootstrap(
    async () => mount,
    async () => {
      throw new PrepareError('Restart River Pilot to finish.');
    },
  );
  const alert = document.querySelector('[role="alert"]')?.textContent;
  expect(alert).toBe('Restart River Pilot to finish.');
  expect(alert).not.toContain('has not been reset');
  expect(mount).not.toHaveBeenCalled();
});

it('reports a backend that failed only once following is done', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') throw new Error('no daemon answered');
    return command === 'startup_migration' || command === 'startup_daemon_starting' ? null : 50;
  });
  let finish!: () => void;
  const follow = vi.fn(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );
  const loading = bootstrap(async () => () => {}, follow);
  await vi.waitFor(() => expect(follow).toHaveBeenCalledOnce());
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(document.querySelector('[role="alert"]')).toBeNull();
  finish();
  await loading;
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('no daemon answered');
});

it('starts the backend again once a deletion it followed is done, after it failed meanwhile', async () => {
  let attempts = 0;
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') {
      attempts += 1;
      if (attempts === 1) throw new Error('no daemon answered while it deleted');
      return 5000;
    }
    return command === 'startup_migration' || command === 'startup_daemon_starting' ? null : 50;
  });
  const mount = vi.fn();
  await bootstrap(
    async () => mount,
    async () => true,
  );
  expect(attempts).toBe(2);
  expect(mount).toHaveBeenCalledOnce();
});

it('claims nothing about the data when it fails after following a deletion', async () => {
  vi.spyOn(console, 'error').mockImplementation(() => {});
  const alert = () => document.querySelector('[role="alert"]')?.textContent ?? '';
  // Both starts fail after a deletion was followed.
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (command === 'initialize') throw new Error('no daemon answered');
    return command === 'startup_migration' || command === 'startup_daemon_starting' ? null : 50;
  });
  await bootstrap(
    async () => () => {},
    async () => true,
  );
  expect(alert()).toContain('no daemon answered');
  expect(alert()).not.toContain('has not been reset');
  // The app fails to load after a deletion was followed.
  document.getElementById('startup-message')?.removeAttribute('role');
  vi.mocked(invoke).mockImplementation(async () => 50);
  await bootstrap(
    async () => {
      throw new Error('the app did not load');
    },
    async () => true,
  );
  expect(alert()).toContain('the app did not load');
  expect(alert()).not.toContain('has not been reset');
  // With no deletion followed, a failure still says the data is as it was.
  document.getElementById('startup-message')?.removeAttribute('role');
  await bootstrap(
    async () => {
      throw new Error('the app did not load');
    },
    async () => false,
  );
  expect(alert()).toContain('Existing data has not been reset.');
});

it.each([
  ['Linux x86_64', 'linux'],
  ['Win32', 'windows'],
] as const)(
  'provides Quit, Retry, and Ctrl+Q on frameless startup failure and releases Ctrl+Q after mount (%s)',
  async (platform, platformFlag) => {
    vi.spyOn(console, 'error').mockImplementation(() => {});
    vi.stubGlobal('navigator', { platform });
    const win = window as unknown as Record<string, unknown>;
    win.__TAURI_INTERNALS__ = {};
    document.body.innerHTML =
      '<div id="root"><div class="startup-shell"><p id="startup-message" role="status">Opening saved threads…</p></div></div>';
    try {
      // 1. Failure path: top-right Quit button, Retry/Quit action buttons, and Ctrl+Q all work.
      vi.mocked(invoke).mockImplementation(async (command) => {
        if (command === 'initialize') throw new Error('daemon failed');
        return 50;
      });
      const mount = vi.fn();
      await bootstrap(async () => mount);
      expect(mount).not.toHaveBeenCalled();
      expect('customHeader' in document.documentElement.dataset).toBe(true);
      expect(platformFlag in document.documentElement.dataset).toBe(true);

      const close = document.querySelector<HTMLButtonElement>('.startup-close')!;
      expect(close).not.toBeNull();
      close.click();
      expect(invoke).toHaveBeenCalledWith('quit');

      vi.mocked(invoke).mockClear();
      const actionButtons = [
        ...document.querySelectorAll<HTMLButtonElement>('.startup-actions button'),
      ];
      expect(actionButtons.map((button) => button.textContent)).toEqual(['Retry', 'Quit']);
      actionButtons[1].click();
      expect(invoke).toHaveBeenCalledWith('quit');

      vi.mocked(invoke).mockClear();
      const ctrlQ = new KeyboardEvent('keydown', {
        key: 'q',
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      });
      window.dispatchEvent(ctrlQ);
      expect(ctrlQ.defaultPrevented).toBe(true);
      expect(invoke).toHaveBeenCalledWith('quit');

      // 2. Successful mount hands Ctrl+Q off to App (startup listener is cleaned up).
      vi.mocked(invoke).mockReset().mockResolvedValue(50);
      document.body.innerHTML =
        '<div id="root"><div class="startup-shell"><p id="startup-message" role="status">Opening…</p></div></div>';
      const mountOk = vi.fn();
      await bootstrap(async () => mountOk);
      expect(mountOk).toHaveBeenCalledOnce();

      vi.mocked(invoke).mockClear();
      const afterMountCtrlQ = new KeyboardEvent('keydown', {
        key: 'q',
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      });
      window.dispatchEvent(afterMountCtrlQ);
      expect(afterMountCtrlQ.defaultPrevented).toBe(false);
      expect(invoke).not.toHaveBeenCalledWith('quit');
      expect(document.querySelector('.startup-actions')).toBeNull();
    } finally {
      delete win.__TAURI_INTERNALS__;
      delete document.documentElement.dataset.customHeader;
      delete document.documentElement.dataset.linux;
      delete document.documentElement.dataset.windows;
    }
  },
);
