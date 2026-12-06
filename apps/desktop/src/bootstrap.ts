import { applyPalette, currentPalette } from './colorTheme';
import { invoke } from '@tauri-apps/api/core';
import { probeSimulators } from './simulatorAvailable';
import { guardFileDrops } from './dropGuard';
import { listenForQuit } from './quit';

/** The daemon's progress copying the Mac app's old store, as `startup_migration` reports it. */
interface Migration {
  phase: string;
  files_done: number;
  files_total: number;
  bytes_done: number;
  bytes_total: number;
}

/** How long startup waits with nothing to show for it. */
const STALL_MS = 60_000;

function showMigration(message: HTMLElement, progress: Migration) {
  const title = document.createElement('span');
  title.textContent = 'Moving your River Pilot data to its new location';
  const bar = document.createElement('progress');
  bar.max = 1;
  bar.value = progress.bytes_total > 0 ? progress.bytes_done / progress.bytes_total : 0;
  const detail = document.createElement('span');
  const count = (value: number) => value.toLocaleString('en-US');
  detail.textContent = `${count(progress.files_done)} of ${count(progress.files_total)} files · ${progress.phase}`;
  message.replaceChildren(title, bar, detail);
  message.classList.add('startup-migration');
}

let activeStartupKeys: (() => void) | undefined;

function installStartupCustomChrome() {
  activeStartupKeys?.();
  const shell = document.querySelector<HTMLElement>('.startup-shell');
  if (shell && !shell.querySelector('.startup-close')) {
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'startup-close';
    close.setAttribute('aria-label', 'Quit');
    close.title = 'Quit (Ctrl+Q)';
    close.dataset.tauriDragRegion = 'false';
    close.textContent = '×';
    close.addEventListener('click', () => {
      void invoke('quit');
    });
    shell.append(close);
  }
  const onKeyDown = (event: KeyboardEvent) => {
    if (
      !event.defaultPrevented &&
      event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      !event.shiftKey &&
      event.key.toLowerCase() === 'q'
    ) {
      event.preventDefault();
      void invoke('quit');
    }
  };
  window.addEventListener('keydown', onKeyDown);
  const release = () => {
    window.removeEventListener('keydown', onKeyDown);
    if (activeStartupKeys === release) activeStartupKeys = undefined;
  };
  activeStartupKeys = release;
  return release;
}

function showStartupActions(message: HTMLElement) {
  const parent = message.parentElement;
  if (!parent || parent.querySelector('.startup-actions')) return;
  const actions = document.createElement('div');
  actions.className = 'startup-actions';
  actions.dataset.tauriDragRegion = 'false';
  const retry = document.createElement('button');
  retry.type = 'button';
  retry.textContent = 'Retry';
  retry.addEventListener('click', () => {
    window.location.reload();
  });
  const quit = document.createElement('button');
  quit.type = 'button';
  quit.textContent = 'Quit';
  quit.addEventListener('click', () => {
    void invoke('quit');
  });
  actions.append(retry, quit);
  parent.append(actions);
}

/** A failure of the work `bootstrap`'s `follow` does, which says its own. */
export class PrepareError extends Error {}

/**
 * Starts the window: reveals it, starts the backend, loads the app and mounts
 * it, failing if nothing moves for `STALL_MS`. `follow`, when given, runs
 * while the backend starts and before the app loads, for as long as it
 * takes; while it says it holds the screen, nothing counts as stalled. A
 * `PrepareError` it throws is shown as it is, and a backend that failed is
 * reported only once it is done.
 */
export async function bootstrap(
  load: () => Promise<() => void>,
  follow?: (holding: (on: boolean) => void) => Promise<boolean | void>,
) {
  // Before the window is revealed, and whether or not the app mounts.
  guardFileDrops();
  const saved = localStorage.getItem('river-pilot-theme');
  const dark =
    saved === 'dark' || (saved !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  // Only macOS draws its window controls over the title bar.
  const platform = navigator.platform.toLowerCase();
  if (platform.includes('mac')) document.documentElement.dataset.mac = '';
  // Linux and Windows use a frameless window with an in-app header bar and window controls.
  const isLinux = platform.includes('linux');
  const isWindows = platform.includes('win');
  const customFrameless = (isLinux || isWindows) && '__TAURI_INTERNALS__' in window;
  if (customFrameless) {
    document.documentElement.dataset.customHeader = '';
    if (isLinux) document.documentElement.dataset.linux = '';
    if (isWindows) document.documentElement.dataset.windows = '';
  }
  const releaseStartupKeys = customFrameless ? installStartupCustomChrome() : undefined;
  applyPalette(currentPalette());
  performance.mark('river-pilot-startup-shell');
  let poll: ReturnType<typeof setInterval> | undefined;
  let settled = false;
  // Whether `follow` followed a deletion of local history this launch: a
  // failure then claims nothing about the data, which the record speaks for.
  let followed = false;
  try {
    await listenForQuit();
    const revealed = await invoke<number>('frontend_ready', { dark });
    probeSimulators();
    const revealedAt = performance.now();
    performance.mark('river-pilot-startup-revealed', { detail: { nativeElapsedMs: revealed } });
    await new Promise<void>((resolve) =>
      requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
    );
    performance.mark('river-pilot-startup-painted', {
      detail: { nativeElapsedMs: revealed + performance.now() - revealedAt },
    });
    let progressed = Date.now();
    let holding = false;
    const initialize = () =>
      invoke<number>('initialize').then(
        (ready) => ({ ready }),
        (error: unknown) => ({ error }),
      );
    const initializing = initialize();
    const started = (async () => {
      if (follow) {
        try {
          followed =
            (await follow((on) => {
              holding = on;
              progressed = Date.now();
            })) === true;
        } finally {
          holding = false;
          progressed = Date.now();
        }
      }
      const [first, mount] = await Promise.all([initializing, load()]);
      // A start the deletion held up is tried again once it is done.
      const initialized = 'error' in first && followed ? await initialize() : first;
      if ('error' in initialized) throw initialized.error;
      return [initialized.ready, mount] as const;
    })();
    const [ready, mount] = await Promise.race([
      started,
      new Promise<never>((_resolve, reject) => {
        poll = setInterval(() => {
          if (holding) progressed = Date.now();
          void invoke<Migration | null>('startup_migration').then(
            (progress) => {
              const message = document.getElementById('startup-message');
              if (settled || !progress || typeof progress !== 'object' || !message) return;
              progressed = Date.now();
              showMigration(message, progress);
            },
            () => {},
          );
          // A daemon waiting for the one before it to let the store go says
          // what it waits for, however long that takes.
          void invoke<string | null>('daemon_waiting').then(
            (waiting) => {
              const message = document.getElementById('startup-message');
              if (settled || typeof waiting !== 'string' || !message) return;
              progressed = Date.now();
              message.classList.remove('startup-migration');
              message.textContent = waiting;
            },
            () => {},
          );
          // A daemon that holds its socket is still opening the saved threads.
          void invoke<boolean>('startup_daemon_starting').then(
            (starting) => {
              if (!settled && starting === true) progressed = Date.now();
            },
            () => {},
          );
          if (Date.now() - progressed >= STALL_MS)
            reject(
              new Error(
                'Opening saved threads exceeded 60 seconds. Restart River Pilot and check the application logs.',
              ),
            );
        }, 1_000);
      }),
    ]);
    performance.mark('river-pilot-startup-backend', { detail: { nativeElapsedMs: ready } });
    releaseStartupKeys?.();
    mount();
  } catch (error) {
    settled = true;
    const message = document.getElementById('startup-message');
    if (message) {
      message.setAttribute('role', 'alert');
      message.textContent =
        error instanceof PrepareError
          ? error.message
          : followed
            ? `River Pilot could not start: ${String(error)}`
            : `River Pilot could not start: ${String(error)}\nExisting data has not been reset.`;
      showStartupActions(message);
    }
    console.error('River Pilot startup failed', error);
  } finally {
    settled = true;
    clearInterval(poll);
  }
}
