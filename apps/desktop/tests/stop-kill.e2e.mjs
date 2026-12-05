import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined, `invoke ${command}`);
  return response.value;
}

const thread = async (id) => (await invoke('snapshot')).threads.find((t) => t.id === id);
const linkControl = (name, value) =>
  writeFileSync(join(process.env.RIVER_PILOT_TEST_LINK_CONTROL, name), value);

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

const pidFile = (name) => join(process.env.RIVER_PILOT_TEST_WORKSPACE, name);
const readPid = (name) => Number(readFileSync(pidFile(name), 'utf8'));

/**
 * A thread whose turn waits on a tool, `exec sleep 600`, that left a child in
 * a session of its own; returns the thread id and both pids.
 */
async function waitingOnATool(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
  });
  const row = $(`.thread-row[data-thread="${id}"] .thread-select`);
  await row.waitForEnabled({ timeout: 30_000 });
  await row.click();
  await $('.messages[data-history-loaded="true"]').waitForExist();
  for (const name of ['remote-hang.pid', 'escaped.pid']) rmSync(pidFile(name), { force: true });
  await invoke('act', {
    action: { action: 'send', id, prompt: 'escaped tool fixture', skills: [], attachments: [] },
  });
  await $('button=Allow once').click();
  await browser.waitUntil(
    () =>
      ['remote-hang.pid', 'escaped.pid'].every(
        (name) => existsSync(pidFile(name)) && readFileSync(pidFile(name), 'utf8').trim(),
      ),
    { timeoutMsg: 'the tool never started' },
  );
  await browser.waitUntil(async () => (await thread(id)).status === 'running');
  return { id, tool: readPid('remote-hang.pid'), escaped: readPid('escaped.pid') };
}

const openKillDialog = async () => {
  await browser.keys(['Meta', '\\']);
  const dialog = $('dialog.kill-dialog');
  await dialog.waitForDisplayed();
  return dialog;
};

async function killWith(id, choice) {
  const dialog = await openKillDialog();
  await dialog.$(`button=${choice}`).click();
  await browser.waitUntil(async () => (await thread(id)).status === 'killed', {
    timeout: 5_000,
    timeoutMsg: `${choice} left the thread ${(await thread(id)).status}`,
  });
  await $('.composer-footer .stopping').waitForExist({ reverse: true });
}

describe('Stop ends the turn and the Kill shortcut opens the Kill dialog', () => {
  it('Stop ends a turn waiting on a long-running tool and keeps the thread', async () => {
    await browser.waitUntil(
      async () => (await invoke('backend', { method: 'attach', params: {} })).state === 'connected',
      { timeout: 30_000 },
    );
    const { id } = await waitingOnATool('Stopped turn');
    await $('button[aria-label="Stop"]').click();
    await browser.waitUntil(async () => (await thread(id)).status === 'idle', {
      timeoutMsg: `Stop left the thread ${(await thread(id)).status}`,
    });
    assert.equal(await $('dialog.kill-dialog').isExisting(), false, 'Stop asks nothing');
    assert.equal((await thread(id)).queuePaused, true);
    // Stop is offered only while a turn runs.
    await $('button[aria-label="Stop"]').waitForExist({ reverse: true });
    await $('.composer-footer .stopping').waitForExist({ reverse: true });
    await invoke('act', { action: { action: 'kill_thread_and_tools', id } });
  });

  it('the Kill shortcut opens the dialog, and Cancel leaves a thread waiting on a long-running tool alone', async () => {
    const { id, tool, escaped } = await waitingOnATool('Cancelled kill');
    const dialog = await openKillDialog();
    await dialog.$('button=Cancel').click();
    await dialog.waitForExist({ reverse: true });
    assert.equal((await thread(id)).status, 'running');
    assert.ok(alive(tool) && alive(escaped), 'Cancel left the tool running');
    await invoke('act', { action: { action: 'kill_thread_and_tools', id } });
  });

  it('Kill thread and tools stops the thread and every tool process over a slow link', async () => {
    const { id, tool, escaped } = await waitingOnATool('Kill with tools');
    linkControl('delay-ms', '300');
    try {
      await killWith(id, 'Kill thread and tools');
    } finally {
      linkControl('delay-ms', '0');
    }
    await browser.waitUntil(() => !alive(tool), { timeoutMsg: 'the tool survived' });
    await browser.waitUntil(() => !alive(escaped), { timeoutMsg: 'the escaped child survived' });
    assert.equal((await thread(id)).hold, '');
    assert.equal((await thread(id)).queuePaused, true);
  });

  it('Kill thread stops the thread and leaves an escaped child to Kill thread and tools', async () => {
    const { id, tool, escaped } = await waitingOnATool('Kill thread only');
    await killWith(id, 'Kill thread');
    assert.equal((await thread(id)).hold, '');
    assert.equal((await thread(id)).queuePaused, true);
    await browser.waitUntil(() => !alive(tool), { timeoutMsg: 'the tool survived' });
    assert.ok(alive(escaped), 'Kill thread reaches only the tool process group');
    await invoke('act', { action: { action: 'kill_thread_and_tools', id } });
    await browser.waitUntil(() => !alive(escaped), { timeoutMsg: 'the escaped child survived' });
  });
});
