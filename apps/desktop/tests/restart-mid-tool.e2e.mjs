import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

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

const attached = async () =>
  (await invoke('backend', { method: 'attach', params: {} })).state === 'connected';
const replies = () =>
  browser.execute(() =>
    [...document.querySelectorAll('.message.assistant .markdown')].map(
      (body) => body.textContent?.trim() ?? '',
    ),
  );
const resumed = async () =>
  (await replies()).filter((text) => text.includes('Resumed after the restart.'));

describe('a daemon restart in the middle of a tool call', () => {
  it('resumes the turn and gives its caller exactly one result', async () => {
    const id = randomUUID();
    await browser.waitUntil(attached, { timeoutMsg: 'the window never attached to the daemon' });
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Restart mid-tool', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5' },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('restart mid-tool fixture');
    await $('button[aria-label="Send"]').click();
    await $('button=Allow once').click();
    const started = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'restart-mid-tool-started');
    await browser.waitUntil(() => existsSync(started), {
      timeout: 30_000,
      timeoutMsg: 'the tool call never started',
    });

    // The model hears the call still runs once the session's grace for its
    // result ends: the restart comes after that, while the call runs on.
    await browser.waitUntil(
      async () =>
        (await replies()).some((text) => text.includes('Waiting for the tool to finish.')),
      { timeoutMsg: 'the model never heard the tool was still running' },
    );
    const old = Number(process.env.RIVER_PILOT_TEST_DAEMON_PID);
    const socket = join(process.env.XDG_RUNTIME_DIR, 'river-pilot-daemon.sock');
    process.kill(old, 'SIGTERM');
    // The new daemon starts the moment the old one's socket goes, as the
    // window's reconnect starts one once the socket stops answering, while
    // the old one may still be letting the store go: it waits for that and
    // takes the store then.
    await browser.waitUntil(() => !existsSync(socket), {
      interval: 5,
      timeoutMsg: 'the stopped daemon never let its socket go',
    });
    const daemon = spawn(process.env.RIVER_PILOT_TEST_BINARY, ['daemon', 'run'], {
      env: process.env,
      stdio: 'inherit',
      detached: true,
    });
    daemon.unref();
    try {
      await browser.waitUntil(attached, {
        timeout: 30_000,
        timeoutMsg: 'the daemon did not return',
      });
      await browser.waitUntil(async () => (await resumed()).length > 0, {
        timeout: 60_000,
        timeoutMsg: 'the interrupted turn never resumed to a result',
      });
      await browser.pause(5_000);
      assert.deepEqual(await resumed(), ['Resumed after the restart.'], 'exactly one result');
      const early = (await replies()).filter((text) => text.includes('before the restart'));
      assert.deepEqual(early, [], 'the tool ended before the daemon restarted');
    } finally {
      daemon.kill('SIGTERM');
    }
  });
});
