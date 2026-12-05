import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

export async function startFixtureServer(command, args, { env, timeout = 10_000 } = {}) {
  const child = spawn(command, args, { env, stdio: ['ignore', 'pipe', 'inherit'] });
  const closed = new Promise((resolve) => child.once('close', resolve));
  const lines = createInterface({ input: child.stdout });
  const stop = async () => {
    child.kill();
    const deadline = setTimeout(() => child.kill('SIGKILL'), 1000);
    try {
      await closed;
    } finally {
      clearTimeout(deadline);
      lines.close();
    }
  };
  let deadline;
  try {
    const port = await new Promise((resolve, reject) => {
      child.once('error', reject);
      child.once('exit', (code, signal) =>
        reject(new Error(`Fixture server exited before readiness: ${code ?? signal}`)),
      );
      lines.once('line', (line) => {
        const port = Number(line);
        if (!Number.isInteger(port) || port < 1 || port > 65535) {
          reject(new Error(`Invalid fixture server port: ${JSON.stringify(line)}`));
        } else {
          resolve(port);
        }
      });
      deadline = setTimeout(
        () => reject(new Error(`Fixture server did not report a port within ${timeout}ms`)),
        timeout,
      );
    });
    return { port, pid: child.pid, stop };
  } catch (error) {
    await stop();
    throw new Error(`Starting fixture server ${command} ${args.join(' ')}`, { cause: error });
  } finally {
    clearTimeout(deadline);
  }
}
