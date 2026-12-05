import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { after, before, describe, it } from 'mocha';

// What the window shows while the owner of a thread stops answering. Each
// stall-*.e2e.mjs spec runs one PROFILES entry, about two minutes each, so
// the scenario shards can spread them. Each contract line runs in CI once its
// fix lands; RIVER_PILOT_TEST_STALL=1 runs all. The specs join wdio.conf's default
// list with the first fixed line: a spec whose tests are all skipped leaves no
// executed-test receipt.
const FIXED = new Set([1, 2, 3, 4]);
const line = (n) => (process.env.RIVER_PILOT_TEST_STALL === '1' || FIXED.has(n) ? it : it.skip);

const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const fixture = new globalThis.URL(process.env.RIVER_PILOT_TEST_MODEL_URL ?? 'http://127.0.0.1:9').origin;
const STALL_MS = 60_000;
const DEGRADED_WITHIN_MS = 10_000;
const UNRESPONSIVE_AFTER_MS = 15_000;
const RECOVER_MS = 30_000;
const DURATION = /\b\d+\s?[sm]\b/;

const PROFILES = [
  {
    name: 'data lane paused',
    stalls: true,
    start: () => writeFile(join(control, 'stall-data'), ''),
    stop: () => rm(join(control, 'stall-data'), { force: true }),
  },
  {
    name: 'owner frozen',
    stalls: true,
    start: async () => process.kill(Number(process.env.RIVER_PILOT_TEST_PEER_PID), 'SIGSTOP'),
    stop: async () => process.kill(Number(process.env.RIVER_PILOT_TEST_PEER_PID), 'SIGCONT'),
  },
  {
    name: '2 s round trip',
    stalls: false,
    start: () => writeFile(join(control, 'delay-ms'), '1000'),
    stop: () => rm(join(control, 'delay-ms'), { force: true }),
  },
];

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.result;
}

const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find((l) => l.name === 'peer');

async function createPeerThread(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, host: 'peer', model: 'gpt-5.5' },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 30_000 });
  return id;
}

async function open(thread) {
  await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();
  await $('.messages[data-history-loaded="true"]').waitForExist({ timeout: 60_000 });
}

async function send(text) {
  await $('[aria-label="Message"]').setValue(text);
  const button = $('button[aria-label="Send"]');
  await button.waitForEnabled({ timeout: 5_000 });
  await button.click();
}

/** The open transcript top to bottom: a user message by its text, pending or not, else its item id. */
const transcript = () =>
  browser.execute(() => [
    ...[...document.querySelectorAll('.messages article.message, .messages .pending-submission')]
      .filter((node) => !node.closest('.pending-submission') || node.matches('.pending-submission'))
      .map((node) => {
        const pending = node.matches('.pending-submission');
        const user = pending || node.matches('.message.user');
        const text = (node.querySelector('.markdown')?.textContent ?? '').trim();
        return {
          key: user ? `user:${text}` : `item:${node.getAttribute('data-item-id')}`,
          pending,
          state: node.getAttribute('data-send-state'),
        };
      }),
    ...[...document.querySelectorAll('.after-turn li')].map((node) => ({
      key: `user:${(node.querySelector('.after-turn-text')?.textContent ?? '').trim()}`,
      pending: true,
      state: 'after-turn',
    })),
  ]);

const chip = () =>
  browser.execute(() => {
    const button = document.querySelector('.host-chip');
    return {
      kind: [...(button?.classList ?? [])].find((name) => name !== 'host-chip') ?? '',
      dot:
        [...(button?.querySelector('.status-dot')?.classList ?? [])].find(
          (n) => n !== 'status-dot',
        ) ?? '',
      text: button?.querySelector('.host-chip-text')?.textContent ?? '',
      detail: button?.querySelector('.host-chip-detail')?.textContent ?? '',
    };
  });

/** The open thread's turn status: its activity line and request timing. */
const activity = () =>
  browser.execute(() =>
    ['.activity-line', '[aria-label="Request timing"]']
      .map((selector) => document.querySelector(selector)?.textContent?.trim() ?? '')
      .join(' | '),
  );
const LIVE = /Working|Elapsed/;

const release = (gate) =>
  fetch(`${fixture}/test/gates/${encodeURIComponent(gate)}`, { method: 'POST' });

/** Polls `read` until `ok` holds, failing with the last value read after `ms`. */
async function until(read, ok, ms, what) {
  const deadline = Date.now() + ms;
  let seen = await read();
  while (!ok(seen)) {
    if (Date.now() > deadline) throw new Error(`${what}; last read ${JSON.stringify(seen)}`);
    await browser.pause(250);
    seen = await read();
  }
  return seen;
}

/** Pairs present in both samples whose relative order changed between them. */
function moved(before, after) {
  const keys = after.map((row) => row.key);
  const kept = before.map((row) => row.key).filter((key) => keys.includes(key));
  const now = keys.filter((key) => kept.includes(key));
  return kept.join('\n') === now.join('\n') ? null : { before: kept, after: now };
}

/** The seconds a chip label such as "peer · not responding 12 s" counts. */
function seconds(text) {
  const match = /(\d+) (s|m|h)\b/.exec(text);
  return match ? Number(match[1]) * { s: 1, m: 60, h: 3600 }[match[2]] : -1;
}

/** Describes the window while the owner stalls as the PROFILES entry `name` does. */
export function describeStall(name) {
  const profile = PROFILES.find((p) => p.name === name);
  assert.ok(profile, `no stall profile named ${name}`);
  describe(`a thread whose owner ${profile.name}`, function () {
    this.timeout(STALL_MS + 4 * 60_000);
    const tag = randomUUID().slice(0, 8);
    const gate = `stall turn ${tag}`;
    const sends = [1, 2, 3].map((n) => `stall send ${n} ${tag}`);
    let busy;
    let stalled = false;
    /** What the window showed from the stall's start to after it ended: `{ at, rows, chip, stalled }`. */
    const samples = [];

    before(async () => {
      assert.ok(control, 'the scenario runner provides the peer link control directory');
      await browser.waitUntil(async () => (await peerLink())?.synced === true, {
        timeout: 60_000,
        timeoutMsg: 'the hub never synced the peer',
      });
      busy = await createPeerThread(`Busy ${tag}`);
      const idle = await createPeerThread(`Idle ${tag}`);
      await open(busy);
      await send(gate);
      await until(activity, (text) => LIVE.test(text), 30_000, 'the busy turn never showed live');
      await open(idle);
      await until(
        chip,
        (seen) => seen.kind === 'live',
        120_000,
        'the peer link is live before the stall',
      );
      await profile.start();
      stalled = true;
      const started = Date.now();
      const sample = async () =>
        samples.push({
          at: Date.now() - started,
          rows: await transcript(),
          chip: await chip(),
          stalled,
        });
      for (const text of sends) {
        await send(text);
        await sample();
      }
      while (Date.now() < started + STALL_MS) {
        await sample();
        await browser.pause(500);
      }
      await profile.stop();
      stalled = false;
      const recovered = Date.now() + RECOVER_MS;
      while (Date.now() < recovered) {
        await sample();
        await browser.pause(500);
      }
      if (process.env.RIVER_PILOT_TEST_RESULTS) {
        const dir = join(process.env.RIVER_PILOT_TEST_RESULTS, 'stall');
        await mkdir(dir, { recursive: true });
        await writeFile(
          join(dir, `${tag}-samples.json`),
          JSON.stringify({ profile: profile.name, sends, samples }),
        );
      }
    });

    after(async () => {
      if (stalled) await profile.stop();
      await release(gate).catch(() => {});
    });

    line(1)('(1) shows each send while the owner lags and never loses or doubles one', async () => {
      for (const [index, { rows }] of samples.entries()) {
        for (const text of sends.slice(0, Math.min(index + 1, sends.length))) {
          const shown = rows.filter((row) => row.key === `user:${text}`).length;
          assert.equal(shown, 1, `sample ${index}: "${text}" shown ${shown} times`);
        }
      }
      const last = samples.at(-1).rows;
      for (const text of sends) {
        const row = last.find((row) => row.key === `user:${text}`);
        assert.ok(row && !row.pending, `"${text}" never left the outbox: ${JSON.stringify(row)}`);
      }
      if (profile.stalls) {
        const lagging = samples[sends.length + 2].rows.filter((row) => row.pending);
        assert.equal(
          lagging.length,
          sends.length,
          'during the stall each send shows as a pending row',
        );
      }
    });

    line(2)('(2) shows the owner degraded in the status bar from the link alone', async () => {
      const degraded = profile.stalls
        ? (seen) => seen.dot !== 'connected' && DURATION.test(seen.text)
        : (seen) => seen.dot === 'waiting' && /\d+ ms/.test(seen.detail);
      const first = samples.find((sample) => sample.stalled && degraded(sample.chip));
      assert.ok(
        first && first.at <= DEGRADED_WITHIN_MS,
        `degraded within ${DEGRADED_WITHIN_MS / 1000} s; read ${JSON.stringify(samples.filter((s) => s.at <= DEGRADED_WITHIN_MS).at(-1)?.chip)}`,
      );
      if (!profile.stalls) return;
      const later = samples.find((sample) => sample.stalled && sample.at >= first.at + 4_000);
      assert.ok(
        later && seconds(later.chip.text) >= seconds(first.chip.text) + 3,
        `the quiet time keeps counting from the owner's last answer: ${first.chip.text} then ${later?.chip.text}`,
      );
    });

    line(2)('(2) clears the degraded state once the owner answers again', async () => {
      const cleared = samples.at(-1).chip;
      assert.equal(
        cleared.dot,
        'connected',
        `after resume the chip read ${JSON.stringify(cleared)}`,
      );
    });

    line(3)('(3) keeps sends in order and never moves a message already shown', async () => {
      const keys = sends.map((text) => `user:${text}`);
      for (const [index, { rows }] of samples.entries()) {
        const order = rows.map((row) => row.key).filter((key) => keys.includes(key));
        assert.deepEqual(
          order,
          keys.filter((key) => order.includes(key)),
          `sample ${index}: sends out of order`,
        );
      }
      for (let index = 1; index < samples.length; index++) {
        const change = moved(samples[index - 1].rows, samples[index].rows);
        assert.equal(
          change,
          null,
          `sample ${index}: rows changed places ${JSON.stringify(change)}`,
        );
      }
    });

    line(4)(
      '(4) shows the owner not responding instead of Working, and Working again on resume',
      async () => {
        await open(busy);
        await until(
          chip,
          (seen) => seen.kind === 'live',
          120_000,
          'the peer link is live before the stall',
        );
        await profile.start();
        stalled = true;
        const since = Date.now();
        if (!profile.stalls) {
          await browser.pause(UNRESPONSIVE_AFTER_MS + 5_000);
          assert.match(
            await activity(),
            LIVE,
            'a slow owner that still answers keeps its turn live',
          );
        } else {
          const text = await until(
            activity,
            (text) => !LIVE.test(text),
            UNRESPONSIVE_AFTER_MS + 5_000,
            `${UNRESPONSIVE_AFTER_MS / 1000} s into the stall the turn stops reading as live`,
          );
          assert.match(text, /not responding/i);
          assert.match(text, DURATION);
          assert.ok(
            Date.now() - since >= UNRESPONSIVE_AFTER_MS - 1_000,
            'not before the owner has gone quiet',
          );
        }
        await profile.stop();
        stalled = false;
        await until(
          activity,
          (text) => LIVE.test(text),
          RECOVER_MS,
          'after resume the turn reads live',
        );
      },
    );
  });
}
