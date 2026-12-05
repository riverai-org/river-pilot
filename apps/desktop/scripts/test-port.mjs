import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:net';

/** The lowest port the kernel picks on its own, for `listen(0)` and outgoing connections. */
export function ephemeralStart() {
  if (process.platform === 'linux') {
    const range = readFileSync('/proc/sys/net/ipv4/ip_local_port_range', 'utf8');
    return Number(range.trim().split(/\s+/)[0]);
  }
  if (process.platform === 'darwin') {
    const first = spawnSync('/usr/sbin/sysctl', ['-n', 'net.inet.ip.portrange.first'], {
      encoding: 'utf8',
    });
    if (first.status !== 0) throw new Error(`sysctl net.inet.ip.portrange.first: ${first.stderr}`);
    return Number(first.stdout.trim());
  }
  throw new Error(`No ephemeral port range known for ${process.platform}`);
}

function free(port) {
  return new Promise((resolve) => {
    const server = createServer();
    server.once('error', () => resolve(false));
    server.listen(port, '127.0.0.1', () => server.close(() => resolve(true)));
  });
}

/**
 * A free 127.0.0.1 port for a process this one starts, below the kernel's
 * ephemeral range: a port from `listen(0)` returns to that range on close,
 * where any outgoing connection can take it before the child binds it.
 */
export async function childPort() {
  const end = ephemeralStart();
  const start = Math.max(1024, end - 10_000);
  for (let tried = 0; tried < 64; tried++) {
    const port = start + Math.floor(Math.random() * (end - start));
    if (await free(port)) return port;
  }
  throw new Error(`No free 127.0.0.1 port in ${start}-${end - 1} after 64 tries`);
}
