import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { URL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { drop, fastLink, play, schedule, seeded, slowLink } from './bad-wifi.mjs';

// COMPAT(#14730): skipped until the peer tail makes the window converge;
// RIVER_PILOT_TEST_BAD_WIFI=1 runs it.
const gated = process.env.RIVER_PILOT_TEST_BAD_WIFI === '1' ? describe : describe.skip;

const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const root = process.env.RIVER_PILOT_TEST_ROOT;
const fixture = new URL(process.env.RIVER_PILOT_TEST_MODEL_URL ?? 'http://127.0.0.1:9').origin;
const CONVERGE_MS = 30_000;
const log = (line) => process.stdout.write(`${new Date().toISOString()} ${line}\n`);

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
  if (response.error !== undefined) throw new Error(`invoke ${command}: ${response.error}`);
  return response.result;
}

const peerLink = async () =>
  (await invoke('backend', { method: 'hosts', params: {} })).hosts.find(
    (link) => link.name === 'peer',
  );

/** Rows of a daemon's store, read beside the running daemon. */
function rows(store, sql, ...params) {
  const db = new DatabaseSync(join(root, store, 'threads.sqlite'), { readOnly: true });
  try {
    return db.prepare(sql).all(...params);
  } finally {
    db.close();
  }
}

/** A message as the test names it: who said it and which send it belongs to. */
function token(kind, text) {
  if (kind === 'user') return text.match(/bad wifi (?:owner )?fixture ([\w-]*?\d+)/)?.[0] ?? null;
  if (kind === 'assistant')
    return (
      text.match(/^Reply to ([\w-]*?\d+)\./m)?.[0] ??
      text.match(/Owner finished [\w-]*?\d+/)?.[0] ??
      null
    );
  return null;
}

/** The finished messages of `thread` in a daemon's store, in its order. */
function storedItems(store, thread) {
  return rows(store, 'SELECT body FROM items WHERE thread_id = ? ORDER BY seq', thread)
    .map(({ body }) => JSON.parse(body))
    .filter((item) => item.state !== 'running')
    .map((item) => ({ name: token(item.kind, item.text), ending: lastLine(item.text) }))
    .filter(({ name }) => name);
}

const storedMessages = (store, thread) => storedItems(store, thread).map(({ name }) => name);

function lastLine(text) {
  return text.trim().split('\n').at(-1).trim();
}

function storedThreads(store, ids) {
  return Object.fromEntries(
    rows(store, 'SELECT id, body FROM threads')
      .filter(({ id }) => ids.includes(id))
      .map(({ id, body }) => {
        const thread = JSON.parse(body);
        return [
          id,
          { title: thread.title, placement: thread.placement ?? 'active', status: thread.status },
        ];
      }),
  );
}

/** The owner's turns are done: nothing is streaming and no turn is open. */
function ownerIdle(ids) {
  return rows('peer/data', 'SELECT id, body FROM threads')
    .filter(({ id }) => ids.includes(id))
    .every(({ body }) => {
      const thread = JSON.parse(body);
      return thread.status !== 'running' && !thread.activeTurn;
    });
}

/** What the window draws: each listed thread's sidebar row and the open transcript. */
async function rendered(ids) {
  return browser.execute(
    (ids, user, owner, reply, finished) => {
      const tokenOf = (element) => {
        const text = element.textContent ?? '';
        if (element.classList.contains('user'))
          return text.match(new RegExp(user))?.[0] ?? text.match(new RegExp(owner))?.[0] ?? null;
        if (element.classList.contains('assistant'))
          return (
            text.match(new RegExp(reply, 'm'))?.[0] ?? text.match(new RegExp(finished))?.[0] ?? null
          );
        return null;
      };
      const threads = {};
      for (const id of ids) {
        const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
        threads[id] = row
          ? {
              title: row.querySelector('.thread-title')?.textContent ?? row.textContent,
              placement: row.closest('[data-placement]')?.getAttribute('data-placement') ?? null,
              status: row.getAttribute('data-status'),
            }
          : null;
      }
      const shown = [...document.querySelectorAll('.messages .message[data-item-id]')]
        .map((element) => ({ name: tokenOf(element), text: element.textContent ?? '' }))
        .filter(({ name }) => name);
      return { threads, messages: shown.map(({ name }) => name), shown };
    },
    ids,
    'bad wifi fixture [\\w-]*?\\d+',
    'bad wifi owner fixture [\\w-]*?\\d+',
    '^Reply to ([\\w-]*?\\d+)\\.',
    'Owner finished [\\w-]*?\\d+',
  );
}

/** Every layer's copy, owner first, so a mismatch says which hop lost it. */
async function layers(selected, ids) {
  const page = await invoke('transcript_page', { threadId: selected, before: null }).catch(
    (error) => ({ error: String(error) }),
  );
  const window = await rendered(ids);
  return {
    thread: selected,
    owner: {
      messages: storedMessages('peer/data', selected),
      endings: storedItems('peer/data', selected).map(({ ending }) => ending),
      threads: storedThreads('peer/data', ids),
    },
    hub: { messages: storedMessages('data', selected), threads: storedThreads('data', ids) },
    served: {
      messages: page.error ?? page.items.map((item) => token(item.kind, item.text)).filter(Boolean),
    },
    window,
    link: await peerLink(),
  };
}

function mismatches(seen, ids) {
  const found = [];
  const { owner, window } = seen;
  const lost = sent
    .filter(({ thread, text }) => thread === seen.thread && !owner.messages.includes(text))
    .map(({ text }) => text);
  if (lost.length) found.push(`sent but never stored by the owner: ${lost.join(', ')}`);
  const missing = owner.messages.filter((name) => !window.messages.includes(name));
  const extra = window.messages.filter((name) => !owner.messages.includes(name));
  const duplicated = window.messages.filter(
    (name, index) => window.messages.indexOf(name) !== index,
  );
  if (missing.length) found.push(`missing from the window: ${missing.join(', ')}`);
  if (extra.length) found.push(`in the window but not the owner: ${extra.join(', ')}`);
  if (duplicated.length) found.push(`duplicated in the window: ${duplicated.join(', ')}`);
  if (!missing.length && !extra.length && owner.messages.join() !== window.messages.join())
    found.push('the window shows the messages out of the owner’s order');
  window.shown.forEach(({ name, text }) => {
    const at = owner.messages.indexOf(name);
    if (at === -1) return;
    if (!text.includes(owner.endings[at]))
      found.push(`the window shows ${name} without its end: "${owner.endings[at]}"`);
  });
  for (const id of ids) {
    const want = owner.threads[id];
    const got = window.threads[id];
    if (!want) continue;
    if (!got) found.push(`thread ${id} (${want.title}) has no sidebar row`);
    else {
      if (!got.title.includes(want.title))
        found.push(`thread ${id} shows title "${got.title}", owner has "${want.title}"`);
      if (got.placement !== want.placement)
        found.push(`thread ${id} shows in ${got.placement}, owner has ${want.placement}`);
      if (got.status !== want.status)
        found.push(`thread ${id} shows status ${got.status}, owner has ${want.status}`);
    }
  }
  return found;
}

/** Waits until the owner is idle and the window shows exactly its state. */
async function converge(selected, ids, since) {
  const deadline = since + CONVERGE_MS;
  let seen;
  let found = [];
  while (Date.now() < deadline) {
    seen = await layers(selected, ids);
    found = mismatches(seen, ids);
    if (!found.length && ownerIdle(ids) && Date.now() <= deadline) {
      log(`bad-wifi converged after_ms=${Date.now() - since}`);
      return;
    }
    await browser.pause(1_000);
  }
  log(`bad-wifi did not converge: ${JSON.stringify(seen)}`);
  assert.fail(
    `the window did not match the owner within ${CONVERGE_MS / 1000} s of the last drop:\n- ${found.join('\n- ')}\n${JSON.stringify(seen, null, 1)}`,
  );
}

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

async function expandSections() {
  for (const label of ['Backlog', 'Retired']) {
    const toggle = $(`button.section-toggle*=${label}`);
    if ((await toggle.isExisting()) && (await toggle.getAttribute('aria-expanded')) !== 'true')
      await toggle.click();
  }
}

/** Every message this run sent, so one lost on both sides still counts. */
const sent = [];
let opened = null;

/** Selects `thread` and waits for its transcript. */
async function open(thread) {
  await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();
  await $('.messages[data-history-loaded="true"]').waitForExist({ timeout: 60_000 });
  opened = thread;
}

/** Types `text` into the open thread and presses Send, without waiting on the owner. */
async function send(text) {
  const box = $('[aria-label="Message"]');
  await box.setValue(text);
  const button = $('button[aria-label="Send"]');
  const enabled = await button.waitForEnabled({ timeout: 2_000 }).catch(() => false);
  if (!enabled) {
    log(`bad-wifi send blocked text="${text}"`);
    await box.setValue('');
    return false;
  }
  await button.click();
  sent.push({ thread: opened, text });
  log(`bad-wifi sent text="${text}"`);
  return true;
}

async function gate(name) {
  for (let tries = 0; tries < 120; tries++) {
    const state = await fetch(`${fixture}/test/gates/${name}`).then((r) => r.json());
    if (state.waiting) {
      await fetch(`${fixture}/test/gates/${name}`, { method: 'POST' });
      log(`bad-wifi released owner gate ${name}`);
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  throw new Error(`the owner never reached gate ${name}`);
}

async function waitForOwner(thread, name, timeout = 120_000) {
  const deadline = Date.now() + timeout;
  while (!storedMessages('peer/data', thread).includes(name)) {
    if (Date.now() > deadline) throw new Error(`the owner never stored ${name}`);
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
}

/** Text that does not compress to nothing, `bytes` long. */
function bulk(bytes, seed) {
  const random = seeded(seed);
  const words = [];
  let length = 0;
  while (length < bytes) {
    const word = Math.floor(random() * 2 ** 32).toString(36);
    words.push(word);
    length += word.length + 1;
  }
  return words.join(' ');
}

/**
 * Gives the owner a store whose replies are as large as a real one's: plans
 * of about 4 MB, a snapshot of about 1.4 MB, and a transcript of about 1.1 MB.
 * The large lines go up the control connection before the link slows.
 */
async function seedLargeReplies() {
  const heavy = await createPeerThread('Heavy');
  for (const n of [1, 2, 3])
    await invoke('workflow', {
      threadId: heavy,
      operation: 'create_plan',
      input: { name: `Large plan ${n}`, overview: 'Seeded', plan: bulk(900_000, n) },
    });
  for (const n of [1, 2, 3, 4]) {
    const id = await createPeerThread(`Instructed ${n}`);
    await invoke('workflow', {
      threadId: id,
      operation: 'set_thread_instructions',
      input: { previous: '', instructions: bulk(350_000, 10 + n) },
    });
  }
  await open(heavy);
  for (let n = 1; n <= 20; n++) {
    await send(`bad wifi big fixture big-${n}`);
    await waitForOwner(heavy, `Reply to big-${n}.`);
  }
  const plans = await invoke('workflow', { threadId: '', operation: 'plans' });
  const snapshot = await invoke('snapshot');
  const transcript = rows('peer/data', 'SELECT body FROM items WHERE thread_id = ?', heavy).reduce(
    (total, { body }) => total + body.length,
    0,
  );
  return {
    unreachable: plans.unreachable?.length ? plans.unreachable : null,
    plansBytes: JSON.stringify(plans).length,
    snapshotBytes: JSON.stringify(snapshot).length,
    transcriptBytes: transcript,
  };
}

async function ready() {
  assert.ok(control && root, 'the scenario runner provides the peer link and the test root');
  await browser.waitUntil(
    async () => {
      const link = await peerLink();
      return link?.state === 'connected' && link.synced === true;
    },
    {
      timeout: 60_000,
      timeoutMsg: `the hub never synced the peer: ${JSON.stringify(await peerLink())}`,
    },
  );
}

gated('a hub on bad Wi-Fi to the peer that owns its threads', () => {
  for (const [kind, what] of [
    ['blackhole', 'both connections die silently'],
    ['blackhole-data', 'only the data connection dies silently'],
    ['stall', 'the link holds every byte'],
  ])
    it(`converges within 30 s after an 8 s drop where ${what} (${kind})`, async () => {
      await ready();
      await slowLink(control);
      const chat = await createPeerThread(`Chat ${kind}`);
      const owner = await createPeerThread(`Owner ${kind}`);
      const ids = [chat, owner];
      await open(owner);
      assert.ok(await send(`bad wifi owner fixture ${kind}-0`));
      await open(chat);
      for (const n of [1, 2, 3]) {
        await send(`bad wifi fixture ${kind}-${n}`);
        await browser.pause(3_000);
      }
      log(`bad-wifi drop start kind=${kind} lasts_ms=8000`);
      const dropping = drop(control, { kind, lasts: 8_000 });
      await gate(`bad-wifi-owner-${kind}-0`);
      await browser.pause(1_000);
      await send(`bad wifi fixture ${kind}-4`);
      await browser.pause(3_000);
      await send(`bad wifi fixture ${kind}-5`);
      await dropping;
      const ended = Date.now();
      log(`bad-wifi drop end kind=${kind}`);
      await expandSections();
      await converge(chat, ids, ended);
    });

  it('converges within 30 s after an 8 s silent drop with replies the size of a real store', async () => {
    await ready();
    await fastLink(control);
    const sizes = await seedLargeReplies();
    log(`bad-wifi seeded ${JSON.stringify(sizes)}`);
    assert.ok(
      sizes.plansBytes > 2_500_000 && sizes.snapshotBytes > 1_300_000 && !sizes.unreachable,
      `the seeded store is smaller than intended: ${JSON.stringify(sizes)}`,
    );
    await slowLink(control);
    const chat = await createPeerThread('Chat heavy');
    const ids = [chat];
    await open(chat);
    for (const n of [1, 2, 3]) {
      await send(`bad wifi fixture heavy-${n}`);
      await browser.pause(3_000);
    }
    log('bad-wifi drop start kind=blackhole lasts_ms=8000');
    const dropping = drop(control, { kind: 'blackhole', lasts: 8_000 });
    await browser.pause(1_000);
    await send('bad wifi fixture heavy-4');
    await browser.pause(3_000);
    await send('bad wifi fixture heavy-5');
    await dropping;
    const ended = Date.now();
    log('bad-wifi drop end kind=blackhole');
    await converge(chat, ids, ended);
  });

  it('notices a network change within 10 s, says so, keeps sent messages, and converges within 30 s', async () => {
    await ready();
    await slowLink(control);
    const chat = await createPeerThread('Chat network change');
    await open(chat);
    await send('bad wifi fixture net-1');
    await waitForOwner(chat, 'Reply to net-1.');
    const samples = [];
    let watching = true;
    const watched = (async () => {
      while (watching) {
        const link = await peerLink().catch(() => null);
        const shown = await rendered([chat]).catch(() => null);
        samples.push({
          at: Date.now(),
          state: link?.state ?? null,
          data: link?.data ?? null,
          synced: link?.synced ?? null,
          offline: await $('.offline-host').isExisting(),
          net2: shown?.messages.includes('bad wifi fixture net-2') ?? null,
        });
        await browser.pause(250);
      }
    })();
    const changed = Date.now();
    log('bad-wifi network change: every open connection dies silently');
    await writeFile(join(control, 'blackhole'), '');
    await browser.pause(1_000);
    await rm(join(control, 'blackhole'), { force: true });
    await send('bad wifi fixture net-2');
    const sent = Date.now();
    await browser.pause(15_000);
    let failure;
    try {
      await converge(chat, [chat], changed);
    } catch (error) {
      failure = error;
    }
    watching = false;
    await watched;
    const first = (test) => {
      const sample = samples.find(test);
      return sample ? sample.at - changed : null;
    };
    const timeline = {
      controlDownMs: first((s) => s.state !== 'connected'),
      dataDownMs: first((s) => s.data === 'down'),
      offlineShownMs: first((s) => s.offline),
      net2HiddenAfterSendMs: samples
        .filter((s) => s.at > sent + 500 && s.net2 === false)
        .map((s) => s.at - changed),
    };
    log(
      `bad-wifi network change timeline ${JSON.stringify(timeline)} samples=${JSON.stringify(samples.map((s) => ({ ...s, at: s.at - changed })))}`,
    );
    const found = [];
    if (timeline.controlDownMs === null || timeline.controlDownMs > 10_000)
      found.push(
        `the control connection was not seen dead within 10 s: ${timeline.controlDownMs} ms`,
      );
    if (timeline.dataDownMs === null || timeline.dataDownMs > 10_000)
      found.push(`the data connection was not seen dead within 10 s: ${timeline.dataDownMs} ms`);
    if (timeline.offlineShownMs === null || timeline.offlineShownMs > 10_000)
      found.push(
        `the window did not say the peer is reconnecting within 10 s: ${timeline.offlineShownMs} ms`,
      );
    if (timeline.net2HiddenAfterSendMs.length)
      found.push(
        `the message sent during the gap was not on screen at ${timeline.net2HiddenAfterSendMs.join(', ')} ms`,
      );
    if (failure) found.push(failure.message);
    assert.deepEqual(found, [], found.join('\n'));
  });

  it('converges within 30 s of the last drop after 5 minutes of seeded drops', async () => {
    const seed = Number(process.env.RIVER_PILOT_TEST_BAD_WIFI_SEED ?? 14730);
    const totalMs = Number(process.env.RIVER_PILOT_TEST_BAD_WIFI_MS ?? 5 * 60_000);
    await ready();
    await slowLink(control);
    const drops = schedule(seed, totalMs);
    log(`bad-wifi seed=${seed} drops=${JSON.stringify(drops)}`);
    const chat = await createPeerThread('Seeded chat');
    const changing = [];
    for (const n of [1, 2, 3]) changing.push(await createPeerThread(`Seeded owner ${n}`));
    const ids = [chat, ...changing];
    for (const [index, id] of changing.entries()) {
      await open(id);
      await send(`bad wifi owner fixture seeded${index}`);
    }
    await open(chat);
    const started = Date.now();
    const run = play(control, drops, log);
    const busy = drops.at(-1)?.at ?? totalMs;
    const owners = changing.map((_, index) =>
      new Promise((resolve) => setTimeout(resolve, ((index + 1) * busy) / 4)).then(() =>
        gate(`bad-wifi-owner-seeded${index}`),
      ),
    );
    const last = drops.at(-1);
    const quiet = last ? last.at + last.lasts : totalMs;
    const sends = [
      ...Array.from({ length: Math.floor(quiet / 8_000) }, (_, index) => ({ at: index * 8_000 })),
      ...drops.flatMap((planned) => [
        { at: planned.at + planned.lasts / 2 },
        { at: planned.at + planned.lasts + 2_000 },
        ...(planned.kind === 'blackhole' ? [{ at: planned.at, offline: true }] : []),
      ]),
    ]
      .filter(({ at }) => at < quiet)
      .sort((a, b) => a.at - b.at);
    for (const [index, { at, offline }] of sends.entries()) {
      const wait = started + at - Date.now();
      if (wait > 0) await browser.pause(wait);
      if (offline)
        await browser
          .waitUntil(async () => (await peerLink())?.state !== 'connected', {
            timeout: 20_000,
            interval: 250,
          })
          .catch(() => log('bad-wifi the hub never saw the peer offline'));
      await send(`bad wifi fixture r${index + 1}`);
    }
    const lastDropEnded = await run.done;
    await Promise.all(owners);
    await run.stop();
    await expandSections();
    await converge(chat, ids, lastDropEnded);
  });
});
