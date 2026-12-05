#!/usr/bin/env node
// A stand-in for `ssh -T host river-pilot-daemon attach` that tests use as
// `attach.command`: it runs the real daemon attach and forwards bytes
// both ways, the way a TCP link does, with faults switched on through a
// control directory:
//
//   <control>/blackhole   present → swallow every byte both ways and never
//                         close, the shape of a half-open TCP link after a
//                         wake or a NAT timeout. A connection that was
//                         black-holed stays dead for good, as a TCP stream
//                         that lost bytes would; only a connection opened
//                         after the file is gone carries bytes again.
//   <control>/blackhole-up present → swallow only what the client sends.
//   <control>/blackhole-control, <control>/blackhole-data
//                         present → `blackhole` for only the connection
//                         whose hello names that role.
//   <control>/stall       present → hold every byte both ways and deliver
//                         it once the file is gone, the shape of a short
//                         radio outage a TCP stream rides out.
//   <control>/stall-control, <control>/stall-data
//                         present → `stall` for only the connection whose
//                         hello names that role.
//   <control>/delay-ms    a number → hold every byte that long each way.
//   <control>/delay-control-ms, <control>/delay-data-ms
//                         a number → `delay-ms` added for only the
//                         connection whose hello names that role.
//   <control>/delay-control-down-ms, <control>/delay-data-down-ms
//                         a number → `delay-ms` added for only what the
//                         daemon sends on the connection whose hello
//                         names that role, so a ping's round trip waits
//                         that long once.
//   <control>/rate-kbps   a number → pace each direction to that many
//                         kilobytes per second.
//
// Usage: node link-proxy.mjs <control dir> <binary> [args...]
//        node link-proxy.mjs <control dir> unix:<daemon socket>
import { spawn } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { connect } from 'node:net';
import { join } from 'node:path';

const [control, binary, ...args] = process.argv.slice(2);
const child = binary.startsWith('unix:')
  ? socketChild(binary.slice(5))
  : spawn(binary, args, { env: process.env, stdio: ['pipe', 'pipe', 'inherit'] });

/** The daemon's control socket in the shape of a child process. */
function socketChild(path) {
  const socket = connect(path);
  const exits = [];
  socket.on('close', () => exits.forEach((exit) => exit(0)));
  socket.on('error', () => {});
  return {
    stdin: socket,
    stdout: socket,
    on: (_event, exit) => exits.push(exit),
    kill: () => socket.destroy(),
  };
}
const PIECE = 16 * 1024;
// Bytes a direction holds before it stops reading, the way a bottleneck's
// buffer pushes back on TCP.
const BUFFERED = 64 * 1024;

let dead = false;
let role = null;
function blackhole(up) {
  dead ||=
    existsSync(join(control, 'blackhole')) ||
    (role !== null && existsSync(join(control, `blackhole-${role}`)));
  return dead || (up && existsSync(join(control, 'blackhole-up')));
}
function number(name) {
  try {
    return Number(readFileSync(join(control, name), 'utf8')) || 0;
  } catch {
    return 0;
  }
}

function forward(from, to, up) {
  let flushed;
  const done = new Promise((resolve) => (flushed = resolve));
  const queue = [];
  let queued = 0;
  let nextFree = 0;
  let timer = null;
  let ended = false;
  const pump = () => {
    timer = null;
    const now = Date.now();
    const stalled =
      existsSync(join(control, 'stall')) ||
      (role !== null && existsSync(join(control, `stall-${role}`)));
    if (stalled && !blackhole(up)) {
      timer = setTimeout(pump, 50);
      return;
    }
    while (queue.length && queue[0].at <= now) {
      const { bytes } = queue.shift();
      queued -= bytes.length;
      if (!blackhole(up)) to.write(bytes);
    }
    if (queued < BUFFERED) from.resume();
    if (queue.length) timer = setTimeout(pump, Math.max(1, queue[0].at - now));
    else if (ended && !blackhole(up)) {
      to.end();
      flushed();
    }
  };
  from.on('data', (chunk) => {
    if (up && role === null) role = /"role":"(control|data)"/.exec(chunk.toString())?.[1] ?? null;
    if (blackhole(up)) return;
    const delay =
      number('delay-ms') +
      (role === null ? 0 : number(`delay-${role}-ms`)) +
      (role === null || up ? 0 : number(`delay-${role}-down-ms`));
    const rate = number('rate-kbps') * 1024;
    for (let offset = 0; offset < chunk.length; offset += PIECE) {
      const bytes = chunk.subarray(offset, offset + PIECE);
      let at = Date.now() + delay;
      if (rate > 0) {
        nextFree = Math.max(nextFree, Date.now()) + (bytes.length / rate) * 1000;
        at = Math.max(at, nextFree + delay);
      }
      queue.push({ at, bytes });
      queued += bytes.length;
    }
    if (queued >= BUFFERED) from.pause();
    if (!timer) pump();
  });
  from.on('end', () => {
    // A black-holed link never closes; the client must notice on its own.
    ended = true;
    if (!timer) pump();
  });
  return done;
}

forward(process.stdin, child.stdin, true);
const outbound = forward(child.stdout, process.stdout, false);
child.on('exit', (code) => {
  if (!blackhole()) void outbound.then(() => process.exit(code ?? 0));
});
process.on('SIGTERM', () => {
  child.kill('SIGTERM');
  process.exit(0);
});
