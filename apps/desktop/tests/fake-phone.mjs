import { spawn } from 'node:child_process';
import { URL } from 'node:url';

/** Replaces the `code` query parameter in a pairing link before putting it in an error. */
export function redactPairingLink(link) {
  try {
    const parsed = new URL(link);
    if (parsed.searchParams.has('code')) {
      parsed.searchParams.set('code', '<redacted>');
    }
    return parsed.toString();
  } catch {
    return link.replace(/([?&]code=)[^&#]*/gi, '$1<redacted>');
  }
}

/**
 * A version 2 Iroh pairing link's fields:
 * `river-pilot://pair?v=2&node=…&code=…&host=…&name=…` plus optional repeatable
 * `relay` / `addr` hints and `lookup`.
 */
export function readPairingLink(link) {
  const params = new URL(link).searchParams;
  const version = params.get('v');
  if (version !== '2') {
    throw new Error(
      `Expected a version 2 pairing link, got v=${version ?? 'none'}: ${redactPairingLink(link)}`,
    );
  }
  const fields = Object.fromEntries(
    ['node', 'code', 'host', 'name'].map((field) => [field, params.get(field)]),
  );
  for (const [field, value] of Object.entries(fields)) {
    if (!value) throw new Error(`The pairing link has no ${field}: ${redactPairingLink(link)}`);
  }
  return {
    version,
    ...fields,
    relays: params.getAll('relay'),
    addrs: params.getAll('addr'),
    lookup: params.get('lookup') ?? undefined,
  };
}

/**
 * A phone that pairs with the daemon over Iroh (`river-pilot/phone/1`) through the
 * desktop test binary's `test-phone` subcommand (`river-pilot-phone-client`), using
 * the real link parser, P-256 signed hello, six-digit Allow check, and session
 * framing the phone apps use.
 */
export async function pairFakePhone(
  link,
  {
    name = 'E2E phone',
    model = 'E2E Phone',
    os = 'TestOS 1',
    appVersion = '1.4',
    platform = 'other',
    binary = process.env.RIVER_PILOT_TEST_BINARY,
    args = ['test-phone'],
    approve,
  } = {},
) {
  const parsed = readPairingLink(link);
  if (!binary) throw new Error('Set RIVER_PILOT_TEST_BINARY (or pass binary) to run `river-pilot test-phone`');
  if (typeof approve !== 'function') {
    throw new Error(
      'pairFakePhone requires an approve({ digits, link }) callback for Iroh pairing',
    );
  }

  const child = spawn(binary, args, { stdio: ['pipe', 'pipe', 'pipe'] });
  const control = [];
  const frames = [];
  const consumedControl = new Set();
  const consumedFrames = new Set();
  let closed = null;
  let exited = null;
  let stderr = '';
  let buffer = '';
  const waiters = [];
  const wakeAll = () => {
    for (const wake of waiters.splice(0)) wake();
  };

  let settleExit;
  const exitPromise = new Promise((resolve) => {
    settleExit = resolve;
  });
  const markEnded = (info, fallbackReason) => {
    if (!exited) exited = info;
    closed ??= {
      code: info.code ?? 1006,
      reason: stderr.trim() || fallbackReason,
    };
    wakeAll();
    settleExit();
  };
  // Listen on both `close` (after stdio drains) and `error` (spawn ENOENT/EACCES,
  // where Node never emits `close`) so waiters and cleanup always settle.
  child.once('close', (code, signal) => {
    markEnded({ code, signal }, `test-phone exited (${code ?? signal})`);
  });
  child.once('error', (error) => {
    markEnded({ code: null, signal: null, error: error.message }, error.message);
  });
  child.stdin.on('error', (error) => {
    closed ??= {
      code: 1006,
      reason: `test-phone stdin error: ${error.code ?? error.message}`,
    };
    wakeAll();
  });

  const handleStdoutLine = (line) => {
    let message;
    try {
      message = JSON.parse(line);
    } catch (error) {
      closed ??= {
        code: 1006,
        reason: `invalid JSON from test-phone: ${error instanceof Error ? error.message : String(error)} (${line.slice(0, 120)})`,
      };
      if (!exited) child.kill('SIGTERM');
      wakeAll();
      return;
    }
    if (message.type === 'frame') {
      frames.push(message.frame);
    } else {
      if (message.type === 'closed') {
        closed = { code: message.code ?? 1006, reason: message.reason ?? '' };
      }
      control.push(message);
    }
    wakeAll();
  };

  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk) => {
    buffer += chunk;
    let newline;
    while ((newline = buffer.indexOf('\n')) !== -1) {
      const line = buffer.slice(0, newline).trim();
      buffer = buffer.slice(newline + 1);
      if (!line) continue;
      handleStdoutLine(line);
    }
  });
  child.stdout.on('end', () => {
    const trailing = buffer.trim();
    buffer = '';
    if (trailing) handleStdoutLine(trailing);
  });

  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => {
    stderr += chunk;
  });

  const sendLine = (frame) => {
    if (closed || exited || child.stdin.destroyed || child.stdin.writableEnded) {
      throw new Error(
        `The fake phone connection is already closed${closed ? ` (${closed.code} ${closed.reason})` : ''}`,
      );
    }
    child.stdin.write(`${JSON.stringify(frame)}\n`);
  };

  async function waitIn(list, consumed, description, predicate, timeout = 30_000) {
    const deadline = Date.now() + timeout;
    for (;;) {
      const index = list.findIndex((item, i) => !consumed.has(i) && predicate(item));
      if (index !== -1) {
        consumed.add(index);
        return list[index];
      }
      const remaining = deadline - Date.now();
      if (closed || exited || remaining <= 0) {
        const why = closed
          ? `; the connection closed (${closed.code} ${closed.reason})`
          : ` within ${timeout} ms`;
        throw new Error(
          `The fake phone saw no ${description}${why}; control=${JSON.stringify(control.map((c) => c.type))}, frames=${JSON.stringify(frames.map((f) => f.type))}${stderr.trim() ? `, stderr=${stderr.trim()}` : ''}`,
        );
      }
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, remaining);
        waiters.push(() => {
          clearTimeout(timer);
          resolve();
        });
      });
    }
  }

  const nextControl = (description, predicate, timeout) =>
    waitIn(control, consumedControl, description, predicate, timeout);
  const next = (description, predicate, timeout) =>
    waitIn(frames, consumedFrames, description, predicate, timeout);

  async function close() {
    if (!child.stdin.destroyed && !child.stdin.writableEnded) {
      child.stdin.end();
    }
    if (exited) return;
    // Matches `scripts/fixture-server.mjs`: escalate if a stuck helper ignores stdin EOF.
    const escalate = setTimeout(() => {
      if (!exited) child.kill('SIGTERM');
    }, 1000);
    try {
      await exitPromise;
    } finally {
      clearTimeout(escalate);
    }
  }

  let welcomed;
  try {
    sendLine({ link, name, model, os, appVersion, platform });
    const first = await nextControl(
      'awaiting_approval',
      (message) => message.type === 'awaiting_approval' || message.type === 'error',
    );
    if (first.type === 'error') {
      throw new Error(`The daemon refused pairing before approval: ${first.error}`);
    }
    await approve({ digits: first.digits, link: parsed });
    const outcome = await nextControl(
      'welcomed',
      (message) => message.type === 'welcomed' || message.type === 'error',
    );
    if (outcome.type === 'error') {
      throw new Error(`The daemon refused pairing after approval: ${outcome.error}`);
    }
    welcomed = outcome;
  } catch (error) {
    if (!child.stdin.destroyed && !child.stdin.writableEnded) child.stdin.end();
    if (!exited) child.kill('SIGTERM');
    await exitPromise;
    throw error;
  }

  let calls = 0;
  return {
    device: welcomed.device,
    host: welcomed.host,
    frames,
    next,
    /** Sends `call` to the host it paired with and waits for its result or error frame. */
    async call(call, args = {}) {
      const id = ++calls;
      sendLine({ type: 'call', host: welcomed.host.id, id, call, args });
      return next(
        `answer to ${call}`,
        (frame) => (frame.type === 'result' || frame.type === 'error') && frame.id === id,
      );
    },
    /** How the daemon closed the session, once it has. */
    get closed() {
      return closed;
    },
    close,
  };
}
