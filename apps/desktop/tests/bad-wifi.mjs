// A bad Wi-Fi link for tests/link-proxy.mjs: a slow, high-latency link with
// seeded random outages, so a failing run replays with the same drops.
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

/** 450 ms round trip and about 100 KB/s each way. */
export const BAD_WIFI = { delayMs: 225, rateKbps: 100 };

/** mulberry32: a small seeded generator, so a seed names one run's drops. */
export function seeded(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * The outages of one run: every 20–60 s, a 2–10 s outage. A `stall` holds
 * bytes and delivers them after, as TCP rides out a short radio gap; a
 * `blackhole` kills every open connection without a FIN, as a network
 * change does, so the client must notice and dial again.
 */
export function schedule(seed, totalMs) {
  const random = seeded(seed);
  const drops = [];
  let at = 0;
  for (;;) {
    at += 20_000 + random() * 40_000;
    const lasts = 2_000 + random() * 8_000;
    if (at + lasts > totalMs) return drops;
    drops.push({
      at: Math.round(at),
      lasts: Math.round(lasts),
      kind: random() < 0.5 ? 'stall' : 'blackhole',
    });
    at += lasts;
  }
}

/** Slows the link the proxy in `control` carries to `BAD_WIFI`. */
export async function slowLink(control, { delayMs, rateKbps } = BAD_WIFI) {
  await writeFile(join(control, 'delay-ms'), String(delayMs));
  await writeFile(join(control, 'rate-kbps'), String(rateKbps));
}

/** Gives the proxy in `control` its full speed back. */
export async function fastLink(control) {
  await rm(join(control, 'delay-ms'), { force: true });
  await rm(join(control, 'rate-kbps'), { force: true });
}

/** Holds one outage of `kind` for `lasts` ms. */
export async function drop(control, { kind, lasts }) {
  const file = join(control, kind);
  await writeFile(file, '');
  await new Promise((resolve) => setTimeout(resolve, lasts));
  await rm(file, { force: true });
}

/**
 * Runs `drops` against the proxy in `control` from now on, logging each.
 * `done` resolves with the time the last outage ended. `stop` ends the run
 * and clears any outage in force.
 */
export function play(control, drops, log = (line) => process.stdout.write(`${line}\n`)) {
  const started = Date.now();
  let stopped = false;
  const done = (async () => {
    let ended = Date.now();
    for (const planned of drops) {
      const wait = started + planned.at - Date.now();
      if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
      if (stopped) return ended;
      log(`bad-wifi drop start kind=${planned.kind} lasts_ms=${planned.lasts} at_ms=${planned.at}`);
      await drop(control, planned);
      ended = Date.now();
      log(`bad-wifi drop end kind=${planned.kind} at_ms=${ended - started}`);
    }
    return ended;
  })();
  return {
    done,
    async stop() {
      stopped = true;
      for (const kind of ['stall', 'blackhole']) await rm(join(control, kind), { force: true });
    },
  };
}
