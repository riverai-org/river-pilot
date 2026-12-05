import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

export async function runGuarded(command, args, { env, monitor, timeout = 30_000 }) {
  let runner;
  let failure;
  let closing = false;
  const stop = () => {
    if (runner?.pid && runner.exitCode === null && runner.signalCode === null) {
      try {
        process.kill(-runner.pid, 'SIGKILL');
      } catch (error) {
        if (error.code !== 'ESRCH') throw error;
      }
      runner = undefined;
    }
  };
  const guard = spawn(monitor.command, monitor.args, {
    env,
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const guardClosed = new Promise((resolve) => guard.once('close', resolve));
  const signals = ['SIGINT', 'SIGTERM'].map((signal) => {
    const handler = () => {
      failure ??= new Error(`Desktop tests interrupted by ${signal}`);
      stop();
      guard.kill('SIGKILL');
    };
    process.once(signal, handler);
    return [signal, handler];
  });
  let timer;
  const lines = createInterface({ input: guard.stdout });
  try {
    await new Promise((resolve, reject) => {
      const fail = (error) => {
        failure ??= error;
        stop();
        reject(failure);
      };
      guard.on('error', (error) =>
        fail(new Error('Starting desktop focus monitor', { cause: error })),
      );
      guard.on('exit', (code, signal) => {
        if (!closing)
          fail(new Error(`Desktop focus monitor exited unexpectedly: ${code ?? signal}`));
      });
      lines.on('line', (line) => {
        try {
          const event = JSON.parse(line);
          if (event.violation) {
            fail(new Error(`${event.violation} (pid ${event.pid}). Desktop tests stopped.`));
          } else if (event.ready === true) {
            clearTimeout(timer);
            resolve();
          } else {
            fail(new Error(`Invalid desktop focus monitor event: ${line}`));
          }
        } catch (error) {
          fail(error);
        }
      });
      timer = setTimeout(
        () => fail(new Error('Desktop focus monitor did not start within its deadline')),
        timeout,
      );
    });
    if (failure) throw failure;
    const status = await new Promise((resolve, reject) => {
      runner = spawn(command, args, { env, stdio: 'inherit', detached: true });
      runner.once('error', reject);
      runner.once('close', (code) => resolve(code ?? 1));
    });
    if (failure) throw failure;
    return status;
  } finally {
    closing = true;
    for (const [signal, handler] of signals) process.removeListener(signal, handler);
    clearTimeout(timer);
    stop();
    guard.kill('SIGKILL');
    await guardClosed;
    lines.close();
  }
}
