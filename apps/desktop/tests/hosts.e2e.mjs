import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { spawn, spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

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

const hosts = () => invoke('backend', { method: 'hosts', params: {} });
const peerLink = async () => (await hosts()).hosts.find((link) => link.name === 'peer');
const chip = () => $('.host-chip');
const message = () => $('[aria-label="Message"]');
const control = process.env.RIVER_PILOT_TEST_PEER_LINK_CONTROL;
const peerConfig = join(control ?? '', '..', 'peer', 'config', 'river-pilot');

async function waitForPeer(state, timeout = 30_000) {
  await browser.waitUntil(async () => (await peerLink())?.state === state, {
    timeout,
    timeoutMsg: `the peer link never became ${state}: ${JSON.stringify(await peerLink())}`,
  });
}

/**
 * The skills list, opened from the context popover's link: the loaded count
 * the link shows, and each row's name and state. It closes on Escape.
 */
async function contextMenu(name) {
  const ring = $('.context-ring');
  await ring.waitForDisplayed();
  if ((await ring.getAttribute('aria-expanded')) !== 'true') await ring.click();
  const link = $('.context-usage .context-skills');
  await link.waitForDisplayed();
  const loaded = /(\d+) loaded/.exec(await $('.context-usage .context-skills-row').getText());
  await link.click();
  const dialog = $('dialog.skills-dialog');
  await dialog.waitForDisplayed();
  if (name && process.env.RIVER_PILOT_TEST_RESULTS)
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, `${name}-${theme}.png`));
    }
  const rows = await browser.execute(() =>
    [...document.querySelectorAll('[aria-label="Detected skills"] li')].map((row) => [
      row.querySelector('button')?.textContent,
      row.querySelector('small:last-child')?.textContent,
      row.querySelector('small')?.textContent,
    ]),
  );
  await browser.keys('Escape');
  await dialog.waitForExist({ reverse: true });
  return { loaded: loaded ? Number(loaded[1]) : null, rows };
}

/** Waits until the Context menu shows `skill` loaded, counted with the always-on files. */
async function waitForLoaded(skill) {
  let menu;
  await browser.waitUntil(
    async () => {
      menu = await contextMenu();
      const always = menu.rows.filter(([, state]) => /^always/.test(state ?? '')).length;
      const read = menu.rows.filter(([, state]) => state === 'loaded').length;
      return (
        menu.rows.some(([row, state]) => row === skill && state === 'loaded') &&
        menu.loaded === always + read
      );
    },
    { timeout: 15_000, timeoutMsg: `${skill} never showed loaded: ${JSON.stringify(menu)}` },
  );
  return menu;
}

async function send(text) {
  await message().setValue(text);
  const button = await $('button[aria-label="Send"]');
  await button.waitForEnabled();
  const count = (await $$('.message.user')).length;
  await button.click();
  await browser.waitUntil(
    async () => (await message().getValue()) === '' && (await $$('.message.user')).length > count,
    { timeoutMsg: 'Sent message did not appear in the transcript' },
  );
}

describe('a hub linked to a peer daemon', () => {
  const peerThread = randomUUID();
  const localThread = randomUUID();

  it('lists the peer, creates a thread there, and shows where each thread runs', async () => {
    assert.ok(control, 'the scenario runner provides the peer link control directory');
    await waitForPeer('connected');
    await browser.waitUntil(async () => (await peerLink())?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    const listed = await hosts();
    assert.equal(listed.config.defaultHost, 'peer');
    await invoke('workflow', {
      threadId: peerThread,
      operation: 'create',
      input: { title: 'On the peer', host: 'peer', model: 'gpt-5.5' },
    });
    await $(`[data-thread="${peerThread}"]`).waitForDisplayed();
    const peerId = (await peerLink()).id;
    const created = (await invoke('snapshot')).threads.find((t) => t.id === peerThread);
    assert.equal(created.host, peerId, 'the thread is owned by the peer');
    assert.equal(created.cwd, process.env.RIVER_PILOT_TEST_PEER_WORKSPACE);
    const glyph = await $(`[data-thread="${peerThread}"] .host-glyph`);
    assert.equal(await glyph.getAttribute('data-host'), 'peer');
    await invoke('workflow', {
      threadId: localThread,
      operation: 'create',
      input: { title: 'On this machine', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
    });
    await $(`[data-thread="${localThread}"]`).waitForDisplayed();
    assert.equal(
      await $(`[data-thread="${localThread}"] .host-glyph`).getAttribute('data-host'),
      (await hosts()).self.name,
    );
  });

  it('runs a turn on the peer and streams its transcript through the hub', async () => {
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
    await browser.waitUntil(async () => /peer/.test(await chip().getText()), {
      timeout: 10_000,
      timeoutMsg: `the chip did not name the peer: ${await chip().getText()}`,
    });
    await send('hello from the hub');
    await browser.waitUntil(async () => (await $$('.message.assistant')).length > 0, {
      timeout: 30_000,
      timeoutMsg: 'the peer never answered through the hub',
    });
    const page = await invoke('transcript_page', { threadId: peerThread, before: null });
    assert.ok(
      page.items.some((item) => item.kind === 'assistant'),
      'the replica holds the assistant reply',
    );
  });

  it('alerts for a peer thread only while another thread is on screen', async () => {
    const alerts = async () =>
      (await invoke('backend', { method: 'test_notifications', params: {} })).shown.filter(
        (shown) => shown.target?.threadId === peerThread,
      );
    const status = async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === peerThread)?.status;
    const replies = async () =>
      (await invoke('transcript_page', { threadId: peerThread, before: null })).items.filter(
        (item) => item.kind === 'assistant' && item.state === 'complete',
      );
    // The turn before finished while the window showed it.
    await browser.waitUntil(async () => (await status()) === 'idle', {
      timeout: 30_000,
      timeoutMsg: 'the peer turn never finished',
    });
    const before = (await replies()).length;
    await $(`[data-thread="${localThread}"] .thread-select`).click();
    await invoke('act', {
      action: {
        action: 'send',
        id: peerThread,
        prompt: 'hello while elsewhere',
        skills: [],
        attachments: [],
      },
    });
    // The alert can reach the window before the reply reaches the replica.
    await browser.waitUntil(
      async () => (await alerts()).length > 0 && (await replies()).length > before,
      {
        timeout: 30_000,
        timeoutMsg: 'the peer thread never alerted while another thread was on screen',
      },
    );
    const shown = await alerts();
    const reply = (await replies())[before];
    assert.deepEqual(
      shown.map((alert) => alert.target.itemId),
      [reply.id],
      'only the reply that landed off screen alerted, so the peer held the one on screen',
    );
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
  });

  it('shows a skill the peer thread read as loaded in its Context menu', async () => {
    await $(`[data-thread="${localThread}"] .thread-select`).click();
    const local = await contextMenu('context-local');
    assert.equal(
      local.loaded,
      local.rows.filter(([, state]) => /^always/.test(state ?? '')).length,
      `a thread that read no skill counts its always-on files: ${JSON.stringify(local)}`,
    );
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
    await send('peer skill fixture');
    await browser.waitUntil(async () => /Peer skill loaded/.test(await $('.messages').getText()), {
      timeout: 30_000,
      timeoutMsg: 'the peer never finished the skill turn',
    });
    const peer = await waitForLoaded('peer-release');
    const always = peer.rows.filter(([, state]) => /^always/.test(state ?? ''));
    assert.ok(
      always.some(([, , path]) => path.startsWith(peerConfig)),
      `the peer's global AGENTS.md is listed from the peer: ${JSON.stringify(peer)}`,
    );
    assert.ok(
      always.every(([, , path]) => !path.startsWith(process.env.RIVER_PILOT_TEST_WORKSPACE)),
      `none of the hub's instruction files are listed for a peer thread: ${JSON.stringify(peer)}`,
    );
    assert.equal(peer.loaded, always.length + 1, 'its instruction files and the skill it read');
    await contextMenu('context-peer');
  });

  it('completes slash skills in a new thread on the peer, served by the peer', async () => {
    const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
    await browser.keys(['Meta', 'n']);
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        const created = snapshot.threads.find((thread) => !before.has(thread.id));
        return created !== undefined && snapshot.view.selected === created.id;
      },
      { timeoutMsg: 'the new thread was never created and selected' },
    );
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await message().waitForDisplayed();
    await browser.waitUntil(
      async () => /peer/.test(await $('button[aria-label="Host"]').getText()),
      {
        timeoutMsg: 'the new thread did not start on the default host, peer',
      },
    );
    await message().setValue('/peer-r');
    await browser.waitUntil(
      async () =>
        /\/peer-release/.test(
          await $('[aria-label="Skill completions"]')
            .getText()
            .catch(() => ''),
        ),
      {
        timeout: 10_000,
        timeoutMsg: `no slash completion in a new peer thread: ${await browser.execute(() =>
          [...document.querySelectorAll('[aria-label="Reported error"], [role="alert"]')]
            .map((e) => e.textContent)
            .join(' | '),
        )}`,
      },
    );
    await message().setValue('');
  });

  async function emptyLocalThread() {
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'New thread',
        untitled: true,
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        model: 'gpt-5.5',
      },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await message().waitForDisplayed();
    return id;
  }
  const threadHost = async (id) => {
    const found = (await invoke('snapshot')).threads.filter((t) => t.id === id);
    assert.equal(found.length, 1, `thread ${id} exists exactly once: ${JSON.stringify(found)}`);
    return found[0].host;
  };
  const hostButton = () => $('button[aria-label="Host"]');
  /** The host New Thread has checked, or null while it is closed. */
  const newThreadHost = () =>
    browser.execute(
      () =>
        document
          .querySelector('[role="radiogroup"][aria-label="Host"] [aria-checked="true"]')
          ?.textContent?.trim() ?? null,
    );
  const menu = () => $('[role="menu"][aria-label="Run on"]');
  const shot = (name) =>
    process.env.RIVER_PILOT_TEST_RESULTS &&
    browser.saveScreenshot(join(process.env.RIVER_PILOT_TEST_RESULTS, name));

  it('opens the host menu from the chip and the cycle-host key without moving or remounting the thread', async () => {
    const { id: self, name: selfName } = (await hosts()).self;
    const id = await emptyLocalThread();
    await invoke('workflow', {
      threadId: id,
      operation: 'set_thread_instructions',
      input: { previous: '', instructions: 'In use, so a pick opens New Thread.' },
    });
    await browser.waitUntil(async () => !(await invoke('views')).closable.includes(id), {
      timeoutMsg: 'the thread still reads as unused after it got instructions',
    });
    await message().setValue('stays here');
    await browser.execute(() => {
      document.querySelector('.composer').dataset.mounted = 'before-menu';
    });
    await shot('host-chip-closed.png');
    await hostButton().click();
    await menu().waitForDisplayed();
    await shot('host-chip-menu.png');
    assert.deepEqual(
      await browser.execute(() =>
        [...document.querySelectorAll('[role="menuitemradio"]')].map((item) => [
          item.dataset.host,
          item.getAttribute('aria-checked'),
          item.getAttribute('aria-disabled'),
          /^\d+ ms$|^$/.test(item.querySelector('.host-menu-detail').textContent),
        ]),
      ),
      [
        [selfName, 'true', null, true],
        ['peer', 'false', null, true],
      ],
    );
    await browser.keys('ArrowDown');
    assert.equal(
      await browser.execute(() => document.activeElement.dataset.host),
      'peer',
      'arrow keys walk the menu',
    );
    await browser.keys('Enter');
    await menu().waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await newThreadHost()) === 'peer', {
      timeoutMsg: 'Enter on the peer row did not open New Thread on the peer',
    });
    await $('button[aria-label="Cancel new thread"]').click();
    await $('button[aria-label="Cancel new thread"]').waitForExist({ reverse: true });
    await browser.keys(['Meta', ';']);
    await menu().waitForDisplayed();
    await browser.keys('Escape');
    await menu().waitForExist({ reverse: true });
    assert.equal(await threadHost(id), self, 'no pick moved the thread');
    await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
    assert.equal(
      await browser.execute(() => document.querySelector('.composer').dataset.mounted),
      'before-menu',
      'the composer was never remounted',
    );
    assert.equal(await message().getValue(), 'stays here', 'the draft is untouched');
    await send('still here');
  });

  it("starts a thread on this machine from a peer thread's host menu, as the new-thread-dialog key does", async () => {
    const { name: selfName } = (await hosts()).self;
    await $(`.thread-row[data-thread="${peerThread}"] .thread-select`).click();
    await browser.waitUntil(async () => (await hostButton().getText()).includes('peer'));
    await hostButton().click();
    await menu().waitForDisplayed();
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await shot(`host-menu-${theme}.png`);
    }
    await $(`[role="menuitemradio"][data-host="${selfName}"]`).click();
    await menu().waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await newThreadHost()) === selfName, {
      timeoutMsg: `clicking ${selfName} did not open New Thread on ${selfName}: ${await newThreadHost()}`,
    });
    for (const theme of ['light', 'dark']) {
      await setTheme(theme);
      await shot(`host-menu-new-thread-${theme}.png`);
    }
    await setTheme('light');
    await $('button[aria-label="Cancel new thread"]').click();
    await $('button[aria-label="Cancel new thread"]').waitForExist({ reverse: true });
    assert.equal(
      await threadHost(peerThread),
      (await peerLink()).id,
      'the peer thread stays on the peer',
    );
  });

  const forkPicker = () => $('[role="menu"][aria-label="Fork to"]');
  const pickerRows = () =>
    browser.execute(() =>
      [...document.querySelectorAll('[role="menu"][aria-label="Fork to"] [role="menuitem"]')].map(
        (item) => [item.textContent, item.getAttribute('aria-disabled'), item.title],
      ),
    );
  const openForkPicker = async () => {
    await $('.message.user .fork-message').waitForExist({ timeout: 30_000 });
    await browser.execute(() => document.querySelector('.message.user .fork-message').click());
    await forkPicker().waitForDisplayed();
  };
  const newThread = async (before) => {
    let created;
    await browser.waitUntil(
      async () => {
        created = (await invoke('snapshot')).threads.find((t) => !before.has(t.id));
        return created !== undefined;
      },
      { timeout: 30_000, timeoutMsg: 'the fork never appeared' },
    );
    return created;
  };

  it('forks from a message to this machine on Enter, and to the peer from its row', async () => {
    const { id: self, name: selfName } = (await hosts()).self;
    const source = await emptyLocalThread();
    await send('fork me');
    await openForkPicker();
    await shot('fork-picker.png');
    assert.deepEqual(await pickerRows(), [
      [selfName, 'false', ''],
      ['peer', 'false', ''],
    ]);
    assert.equal(
      await browser.execute(() => document.activeElement.textContent),
      selfName,
      "the thread's own host is the focused default",
    );
    let before = new Set((await invoke('snapshot')).threads.map((t) => t.id));
    await browser.keys('Enter');
    await forkPicker().waitForExist({ reverse: true });
    const local = await newThread(before);
    assert.equal(local.host, self, 'Enter forks on this machine');
    assert.match(local.title, /\(fork\)$/);

    await $(`[data-thread="${source}"] .thread-select`).click();
    await $('.message.user').waitForExist();
    await openForkPicker();
    await browser.keys('ArrowDown');
    before = new Set((await invoke('snapshot')).threads.map((t) => t.id));
    await browser.keys('Enter');
    const remote = await newThread(before);
    assert.equal(remote.host, (await peerLink()).id, "the fork is the peer's thread");
    assert.match(remote.title, new RegExp(`\\(from ${selfName}\\)$`));
    const page = await invoke('transcript_page', { threadId: remote.id, before: null });
    assert.ok(
      page.items.some((item) => item.kind === 'user' && item.text === 'fork me'),
      'the transcript went with the fork',
    );
    assert.equal(await threadHost(source), self, 'the source stays here');
    await $(`[data-thread="${source}"] .thread-select`).click();
    await $('.message.user .fork-message').waitForExist();
    await openForkPicker();
    await browser.keys('Escape');
    await forkPicker().waitForExist({ reverse: true });
  });

  it('runs a command on the peer through the CLI, saving nothing, and ends it with the CLI', async () => {
    const self = (await hosts()).self;
    const args = (rest) => ['daemon', 'cli', 'exec', '--host', 'peer', ...rest];
    const cli = (rest, input = '') =>
      spawnSync(process.env.RIVER_PILOT_TEST_BINARY, args(rest), {
        env: process.env,
        input,
        encoding: 'utf8',
        timeout: 60_000,
      });
    // Linked hosts are off by default until explicitly allowed on the peer.
    const access = join(peerConfig, 'host-access.toml');
    const defaultRefused = cli(['true']);
    assert.notEqual(defaultRefused.status, 0);
    assert.ok(
      defaultRefused.stderr.includes('turned off in Settings → Hosts'),
      defaultRefused.stderr,
    );

    const secret = `secret-${randomUUID()}`;
    await writeFile(access, `[hosts]\n"${self.id}" = "allow"\n`);
    try {
      await browser.waitUntil(async () => cli(['true']).status === 0, {
        timeout: 30_000,
        timeoutMsg: 'the peer never allowed commands from this host',
      });
      const piped = cli(['-i', '--', 'sh', '-c', 'cat; printf "|%s" "$PWD"'], secret);
      assert.equal(piped.status, 0, piped.stderr);
      assert.match(piped.stdout, new RegExp(`^${secret}\\|/`));
      assert.equal(cli(['exit 3']).status, 3);

      // The command ends when the CLI does.
      const dir = join(process.env.RIVER_PILOT_TEST_WORKSPACE, `exec-${randomUUID()}`);
      await mkdir(dir, { recursive: true });
      const [started, finished] = [join(dir, 'started'), join(dir, 'done')];
      const asking = spawn(
        process.env.RIVER_PILOT_TEST_BINARY,
        args([`touch ${started}; (sleep 3; touch ${finished}) & wait`]),
        { env: process.env, stdio: 'ignore' },
      );
      await browser.waitUntil(async () => existsSync(started), {
        timeout: 30_000,
        timeoutMsg: 'the command never started on the peer',
      });
      asking.kill('SIGKILL');
      await browser.pause(5_000);
      assert.ok(!existsSync(finished), 'the command ran on after the CLI was killed');
      await rm(dir, { recursive: true, force: true });

      // The peer refuses this host's commands again once they are turned off.
      await writeFile(access, `[hosts]\n"${self.id}" = "off"\n`);
      let refused;
      await browser.waitUntil(
        async () => (refused = cli(['true'])).stderr.includes('turned off in Settings → Hosts'),
        { timeout: 30_000, timeoutMsg: 'the peer never refused this host' },
      );
      assert.notEqual(refused.status, 0);
    } finally {
      await rm(access, { force: true });
    }

    // Neither daemon kept the command's input or output. Its first 42
    // bytes encode alone, so their base64 begins the input's and output's.
    const encoded = Buffer.from(secret.slice(0, 42)).toString('base64');
    const peerData = join(control, '..', 'peer', 'data');
    for (const directory of [process.env.RIVER_PILOT_DATA_DIR, peerData]) {
      for (const entry of await readdir(directory, { recursive: true, withFileTypes: true })) {
        if (!entry.isFile()) continue;
        const path = join(entry.parentPath, entry.name);
        const bytes = await readFile(path).catch(() => Buffer.alloc(0));
        assert.ok(!bytes.includes(secret), `${path} holds the secret`);
        // As the link carries it, too.
        assert.ok(!bytes.includes(encoded), `${path} holds the secret, in base64`);
      }
    }
  });

  it('keeps the peer thread readable while the peer is dark and says so above the list', async () => {
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
    await waitForLoaded('peer-release');
    await writeFile(join(control, 'blackhole'), '');
    await waitForPeer('reconnecting', 40_000);
    await $('.offline-host').waitForDisplayed({ timeout: 10_000 });
    assert.match(await $('.offline-host').getText(), /peer offline/);
    assert.ok((await $$('.message.user')).length > 0, 'the transcript stays on screen');
    await browser.execute((id) => {
      const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
      const rect = row.getBoundingClientRect();
      row.dispatchEvent(
        new MouseEvent('contextmenu', {
          bubbles: true,
          clientX: rect.x + 20,
          clientY: rect.y + 10,
        }),
      );
    }, localThread);
    await $('.context-menu').$('button=Fork thread…').click();
    await forkPicker().waitForDisplayed();
    const offlinePeer = (await pickerRows()).find(([name]) => name === 'peer');
    assert.equal(offlinePeer?.[1], 'true', `an offline host cannot be picked: ${offlinePeer}`);
    assert.match(offlinePeer[2], /^peer is /);
    await browser.keys('Escape');
    await forkPicker().waitForExist({ reverse: true });
    await browser.execute((id) => {
      const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
      const rect = row.getBoundingClientRect();
      row.dispatchEvent(
        new MouseEvent('contextmenu', {
          bubbles: true,
          clientX: rect.x + 20,
          clientY: rect.y + 10,
        }),
      );
    }, peerThread);
    await $('.context-menu').$('button=Fork thread…').click();
    await forkPicker().waitForDisplayed();
    assert.ok(
      (await pickerRows()).every(([, disabled]) => disabled === 'true'),
      `nothing can be forked while the owner is offline: ${JSON.stringify(await pickerRows())}`,
    );
    await browser.keys('Escape');
    await forkPicker().waitForExist({ reverse: true });
    const ring = $('.context-ring');
    await ring.waitForDisplayed();
    if ((await ring.getAttribute('aria-expanded')) !== 'true') await ring.click();
    const summary = () => $('.context-usage .context-skills-row .summary');
    await browser.waitUntil(
      async () => (await summary().isExisting()) && (await summary().getText()) === 'owner offline',
      {
        timeout: 15_000,
        timeoutMsg: `the skills link never said the owner is offline: ${await $('.context-usage').getText()}`,
      },
    );
    const offline = await contextMenu('context-peer-offline');
    assert.deepEqual(
      { loaded: offline.loaded ?? null, rows: offline.rows },
      { loaded: null, rows: [] },
      'no count and no rows while the owner is offline',
    );
    await $(`[data-thread="${localThread}"] .thread-select`).click();
    assert.equal(await chip().getText(), (await hosts()).self.name);
    await rm(join(control, 'blackhole'), { force: true });
    await invoke('backend', { method: 'reconnect_host', params: { host: 'peer' } });
    await waitForPeer('connected', 30_000);
    await browser.waitUntil(async () => !(await $('.offline-host').isExisting()), {
      timeout: 10_000,
      timeoutMsg: 'the offline line stayed after the peer returned',
    });
    await $(`[data-thread="${peerThread}"] .thread-select`).click();
    await waitForLoaded('peer-release');
  });

  it('keeps every Hosts row’s buttons inside Settings and clickable, down to a narrow window', async () => {
    // A long name and folder, and a host that never connects: its command
    // exits at once, so nothing is dialed over ssh. Added past the form,
    // whose sheet checks a host over ssh first, so the window loads the
    // hosts again to list it.
    const longHost = 'team@team-box.with-a-long-name.example';
    // And a host whose daemon is from before hosts, which this one asks to
    // update: its row, with Update River Pilot, is the widest.
    const oldHost = 'old@old-box.with-a-long-name.example';
    const oldDaemon = `read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\\([^"]*\\)".*/\\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\\([^"]*\\)".*/\\1/p')
printf '{"hello":{"role":"%s","client":"%s","protocol":1,"host":"old-id","name":"old-box","version":"daemon 0123456789abcdef","instance":"i","capabilities":[],"link_level":2,"shared":false}}\\n' "$role" "$client"
sleep 600`;
    const size = await browser.getWindowSize();
    await invoke('backend', {
      method: 'add_host',
      params: {
        name: longHost,
        workspace: '/home/team/code/a-project-folder-with-a-long-name',
        command: ['false'],
      },
    });
    await invoke('backend', {
      method: 'add_host',
      params: { name: oldHost, workspace: '', command: ['/bin/sh', '-c', oldDaemon] },
    });
    try {
      await browser.refresh();
      await chip().waitForDisplayed();
      await browser.executeAsync((done) =>
        window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
      );
      await $('.settings-window').waitForDisplayed();
      await $('.settings-nav').$('button=Connections').click();
      await $(`.hosts-settings-table tr[data-host="${longHost}"]`).waitForExist({
        timeout: 10_000,
        timeoutMsg: `${longHost} never appeared in Settings → Hosts`,
      });
      await $(`.hosts-settings-table tr[data-host="${oldHost}"]`)
        .$('button=Update River Pilot')
        .waitForExist({
          timeout: 30_000,
          timeoutMsg: `${oldHost} was never offered an update`,
        });
      for (const width of [size.width, 780]) {
        await browser.setWindowSize(width, size.height);
        await browser.waitUntil(() => browser.execute((w) => window.innerWidth <= w + 40, width), {
          timeout: 5_000,
          timeoutMsg: `the window never resized to ${width}`,
        });
        const layout = await browser.execute(
          (name, others) => {
            const table = document.querySelector('.hosts-settings-table');
            table?.scrollIntoView({ block: 'center' });
            const body = document.querySelector('.settings-body')?.getBoundingClientRect();
            const rowOf = (host) =>
              document.querySelector(`.hosts-settings-table tr[data-host="${host}"]`);
            const row = rowOf(name);
            if (!table || !body || !row || others.some((host) => !rowOf(host))) return null;
            const strong = row.querySelector('strong');
            const buttonsOf = (row) =>
              [...row.querySelectorAll('button')].map((button) => {
                const rect = button.getBoundingClientRect();
                const hit = document.elementFromPoint(
                  rect.left + rect.width / 2,
                  rect.top + rect.height / 2,
                );
                return {
                  text: button.textContent?.trim(),
                  width: rect.width,
                  height: rect.height,
                  inside: rect.left >= body.left - 1 && rect.right <= body.right + 1,
                  clickable: hit === button || button.contains(hit),
                };
              });
            return {
              tableFits: table.scrollWidth <= table.clientWidth + 1,
              nameShortened: strong.scrollWidth > strong.clientWidth,
              // Every host's name shows whole, or at least its first few
              // characters before the ellipsis.
              names: [...table.querySelectorAll('td.hosts-cell-host strong')].map((name) => [
                name.textContent,
                name.clientWidth,
                name.scrollWidth,
              ]),
              buttons: buttonsOf(row),
              others: others.map((host) => buttonsOf(rowOf(host))),
            };
          },
          longHost,
          [oldHost],
        );
        assert.ok(layout, `no Hosts row for ${longHost} or ${oldHost} at width ${width}`);
        assert.equal(layout.tableFits, true, `the Hosts table overflowed at width ${width}`);
        assert.deepEqual(
          layout.buttons.map((button) => button.text),
          ['Make default', 'Reconnect', 'Remove'],
        );
        assert.deepEqual(
          layout.others[0].map((button) => button.text),
          ['Update River Pilot', 'Make default', 'Reconnect', 'Remove'],
        );
        for (const button of [...layout.buttons, ...layout.others.flat()]) {
          assert.ok(
            button.width > 0 && button.height > 0,
            `a zero-sized button: ${JSON.stringify(button)}`,
          );
          assert.equal(
            button.inside,
            true,
            `a button outside Settings at width ${width}: ${JSON.stringify(button)}`,
          );
          assert.equal(
            button.clickable,
            true,
            `a button the pointer cannot reach at width ${width}: ${JSON.stringify(button)}`,
          );
        }
        for (const [name, shown, whole] of layout.names)
          assert.ok(
            shown >= Math.min(whole, 60),
            `${name} shows ${shown} of its ${whole}px at width ${width}: ${JSON.stringify(layout)}`,
          );
        if (width === 780) {
          assert.equal(layout.nameShortened, true, 'the long host name shortens at 780');
          if (process.env.RIVER_PILOT_TEST_RESULTS)
            for (const theme of ['light', 'dark']) {
              await setTheme(theme);
              await browser.saveScreenshot(
                join(process.env.RIVER_PILOT_TEST_RESULTS, `hosts-settings-narrow-${theme}.png`),
              );
            }
          await setTheme('light');
        }
      }
      const remove = $(`.hosts-settings-table tr[data-host="${longHost}"]`).$('button=Remove');
      await remove.scrollIntoView({ block: 'center' });
      await remove.click();
      await browser.waitUntil(
        async () => !(await hosts()).config.hosts.some((entry) => entry.name === longHost),
        { timeout: 10_000, timeoutMsg: `Remove did not remove ${longHost}` },
      );
      await browser.keys('Escape');
      await $('.settings-window').waitForExist({ reverse: true });
    } finally {
      for (const host of [longHost, oldHost])
        await invoke('backend', { method: 'remove_host', params: { host } }).catch(() => {});
      await browser.setWindowSize(size.width, size.height);
    }
  });
});
