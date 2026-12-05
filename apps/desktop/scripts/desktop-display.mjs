import { spawn } from 'node:child_process';

/** The Xvfbs this process started that are still running. */
const live = new Set();
const SIGNALS = ['SIGINT', 'SIGTERM'];

function stopAll() {
  for (const xvfb of live) xvfb.kill('SIGTERM');
}

function release() {
  process.off('exit', stopAll);
  for (const signal of SIGNALS) process.off(signal, onSignal);
}

/** Ending the runner by a signal ends its displays, then the runner as the signal would. */
function onSignal(signal) {
  release();
  stopAll();
  process.kill(process.pid, signal);
}

function track(xvfb) {
  if (live.size === 0) {
    process.on('exit', stopAll);
    for (const signal of SIGNALS) process.on(signal, onSignal);
  }
  live.add(xvfb);
  const untrack = () => {
    if (live.delete(xvfb) && live.size === 0) release();
  };
  xvfb.once('close', untrack);
  xvfb.once('error', untrack);
}

/**
 * Its own X display for a scenario on Linux, from an Xvfb of its own, which
 * names a free display itself (`-displayfd`). The app reads a thread only
 * while its window has the focus, and on a display two scenarios share,
 * only one window has it. Without Xvfb the scenario keeps the display it
 * inherited, as before.
 *
 * The display is ready once Xvfb writes its number. Xvfb exiting, or closing
 * that descriptor without a number, fails with what Xvfb printed. An Xvfb
 * stays only as long as its scenario, or until this process ends.
 */
export async function ownDisplay() {
  if (process.platform !== 'linux') return undefined;
  const xvfb = spawn(
    'Xvfb',
    ['-displayfd', '3', '-screen', '0', '1280x1024x24', '-nolisten', 'tcp'],
    { stdio: ['ignore', 'ignore', 'pipe', 'pipe'] },
  );
  track(xvfb);
  let printed = '';
  const collect = (chunk) => {
    printed += chunk;
  };
  xvfb.stderr.on('data', collect);
  try {
    const display = await new Promise((resolveDisplay, reject) => {
      let named = '';
      let closedUnnamed = false;
      const fd = xvfb.stdio[3];
      fd.on('data', (chunk) => {
        named += chunk;
        if (named.includes('\n')) resolveDisplay(`:${named.trim()}`);
      });
      // Xvfb closes the descriptor once it has written the number; closed
      // before that, it never will.
      fd.once('end', () => {
        if (named.includes('\n')) return;
        closedUnnamed = true;
        xvfb.kill('SIGTERM');
      });
      xvfb.once('error', reject);
      xvfb.once('close', (code, signal) => {
        // An Xvfb that exits closes the descriptor too: its exit says why.
        const why =
          code === null && closedUnnamed
            ? 'Xvfb closed its display descriptor without naming a display'
            : `Xvfb exited (${code ?? signal}) before naming its display`;
        reject(new Error(printed.trim() ? `${why}: ${printed.trim()}` : why));
      });
    });
    xvfb.stderr.off('data', collect);
    xvfb.stderr.resume();
    return { display, stop: () => xvfb.kill('SIGTERM') };
  } catch (error) {
    if (error.code === 'ENOENT') return undefined;
    xvfb.kill('SIGTERM');
    throw error;
  }
}
