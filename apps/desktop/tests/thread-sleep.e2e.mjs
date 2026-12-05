import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined);
  return response.result;
}

const id = randomUUID();
const row = () => $(`[data-thread="${id}"]`);
const record = () =>
  invoke('workflow', { threadId: id, operation: 'details', input: { view: 'full' } });
const workflow = (operation, input = {}) => invoke('workflow', { threadId: id, operation, input });
async function menu() {
  await browser.execute((id) => {
    const row = document.querySelector(`[data-thread="${id}"]`);
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', { bubbles: true, clientX: rect.x + 20, clientY: rect.y + 10 }),
    );
  }, id);
  await $('[role="menu"]').waitForDisplayed();
}

async function thread() {
  return (await invoke('snapshot')).threads.find((thread) => thread.id === id);
}

describe('Thread sleep', () => {
  it('sleeps from the context menu, preserves placement, and wakes early without a turn', async () => {
    await workflow('create', { title: 'Sleep fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    const warp = await invoke('act', {
      action: { action: 'create_warp', name: 'Sleeping work', threads: [id] },
    });
    await row().$('.thread-select').click();
    const before = await thread();
    const requests = (await record()).requests;
    await menu();
    await $('button=Sleep…').click();
    await $('dialog[open]').waitForDisplayed();
    await $('button=In 1 hour').click();
    await $('dialog textarea').setValue('Review the editor changes');
    await $('dialog button[type="submit"]').click();
    await $('dialog[open]').waitForExist({ reverse: true });
    await row().$('.thread-indicator.sleeping').waitForDisplayed();
    const sleeping = await thread();
    assert.equal(sleeping.warp, warp.id);
    assert.equal(sleeping.position, before.position);
    assert.equal(sleeping.placement, before.placement);
    assert.equal(sleeping.status, 'idle');
    assert.equal(sleeping.unread, false);
    assert.equal(sleeping.sleep.pending, false);
    const delay = Date.parse(sleeping.sleep.until) - Date.now();
    assert.ok(delay > 3500000 && delay <= 3600000);
    await browser.refresh();
    await row().$('.thread-indicator.sleeping').waitForDisplayed();
    await menu();
    await $('[role="menu"]').$('button=Wake now').click();
    await browser.waitUntil(async () => !(await thread()).sleep);
    assert.deepEqual((await record()).requests, requests);
    assert.equal(
      (await readTranscript(invoke, id)).filter(
        (item) => item.threadId === id && item.kind === 'system',
      ).length,
      0,
    );
  });

  it('delivers one unread reminder at the deadline without running the agent', async () => {
    const requests = (await record()).requests;
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: {
        title: 'Other work',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await $(`[data-thread="${other}"] .thread-select`).click();
    const reminder = 'Review the saved changes';
    await workflow('sleep_thread', {
      until: new Date(Date.now() + 86400000).toISOString(),
      reminder,
    });
    await row().$('.thread-indicator.sleeping').waitForDisplayed();
    const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
    try {
      db.exec('PRAGMA busy_timeout=5000');
      const expired = db
        .prepare(
          `UPDATE threads SET body=json_set(body,'$.sleep.until',?)
           WHERE id=? AND json_extract(body,'$.sleep.pending')=0
           AND json_extract(body,'$.status')='idle'`,
        )
        .run(new Date(Date.now() - 1000).toISOString(), id);
      assert.equal(expired.changes, 1);
    } finally {
      db.close();
    }
    await browser.waitUntil(async () => !(await thread()).sleep, { timeout: 10000 });
    const woke = await thread();
    assert.equal(woke.status, 'idle');
    assert.equal(woke.unread, true);
    await row().$('.thread-indicator.alert').waitForDisplayed();
    assert.equal(await $('.message.system').isExisting(), false);
    await row().$('.thread-select').click();
    await browser.waitUntil(async () => !(await thread()).unread);
    await row().$('.thread-indicator.alert').waitForDisplayed();
    await $('.message.system').waitForDisplayed();
    assert.ok((await $('.message.system').getText()).includes(reminder));
    const reminders = (await readTranscript(invoke, id)).filter(
      (item) => item.threadId === id && item.kind === 'system',
    );
    assert.equal(reminders.length, 1);
    await workflow('wake_thread');
    assert.equal(
      (await readTranscript(invoke, id)).filter(
        (item) => item.threadId === id && item.kind === 'system',
      ).length,
      1,
    );
    assert.deepEqual((await record()).requests, requests);
    await browser.refresh();
    await row().$('.thread-indicator.alert').waitForDisplayed();
    await $('.message.system [aria-label="Dismiss alert"]').waitForDisplayed();
    const geometry = await browser.execute(() => {
      const card = document.querySelector('.message.system');
      const body = card.querySelector('.markdown').getBoundingClientRect();
      const footer = card.querySelector('.message-meta').getBoundingClientRect();
      const bounds = card.getBoundingClientRect();
      card.querySelector('.copy-message').focus();
      return {
        left: footer.left - body.left,
        gap: footer.top - body.bottom,
        inset: bounds.bottom - footer.bottom,
        opacity: window.getComputedStyle(card.querySelector('.message-meta')).opacity,
      };
    });
    assert.equal(geometry.opacity, '1');
    assert.ok(Math.abs(geometry.left) < 1, JSON.stringify(geometry));
    assert.ok(geometry.gap >= 6 && geometry.inset >= 12, JSON.stringify(geometry));
    await browser.saveScreenshot('test-results/thread-sleep-reminder.png');
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('act', 'ipc');
      const held = [];
      window.fetch = (input, options) => {
        if (input === url && JSON.parse(options.body).action.action === 'dismiss_alert') {
          return new Promise((resolve) => held.push({ input, options, resolve }));
        }
        return original(input, options);
      };
      window.dismissGate = {
        held,
        release() {
          window.fetch = original;
          for (const request of held)
            request.resolve(
              new window.Response(JSON.stringify('Dismissal failed for testing'), {
                headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
              }),
            );
        },
      };
    });
    const feedback = await browser.executeAsync((done) => {
      const button = document.querySelector('.message.system [aria-label="Dismiss alert"]');
      const start = window.performance.now();
      const timeout = window.setTimeout(() => {
        observer.disconnect();
        done({
          timedOut: true,
          disabled: button.disabled,
          label: button.textContent,
          connected: button.isConnected,
          held: window.dismissGate.held.length,
        });
      }, 1000);
      const observer = new window.MutationObserver(() => {
        if (!button.disabled) return;
        observer.disconnect();
        window.clearTimeout(timeout);
        done({
          elapsed: window.performance.now() - start,
          label: button.textContent,
          busy: button.getAttribute('aria-busy'),
        });
      });
      observer.observe(button, { attributes: true, childList: true, subtree: true });
      button.click();
    });
    assert.equal(feedback.timedOut, undefined, JSON.stringify(feedback));
    assert.equal(feedback.busy, 'true');
    assert.equal(feedback.label, 'Dismissing…');
    await writeFile(
      'test-results/alert-feedback.json',
      JSON.stringify({ feedback, geometry }, null, 2),
    );
    assert.equal(await browser.execute(() => window.dismissGate.held.length), 1);
    const loggedBefore = await browser.execute(() => (window.__riverPilotDebugLog ?? []).length);
    await browser.execute(() => window.dismissGate.release());
    await browser.waitUntil(
      async () => await $('.message.system [aria-label="Dismiss alert"]').isEnabled(),
    );
    assert.equal(await $('.message.system').isExisting(), true);
    await browser.waitUntil(async () =>
      browser.execute(
        (from) =>
          (window.__riverPilotDebugLog ?? [])
            .slice(from)
            .some((entry) => entry.includes('Dismissal failed for testing')),
        loggedBefore,
      ),
    );
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    assert.equal((await invoke('snapshot')).alerts[id], 1);
    await $('.message.system [aria-label="Dismiss alert"]').click();
    await $('.message.system').waitForExist({ reverse: true });
    await row().$('.thread-indicator[aria-label="Idle"]').waitForDisplayed();
    const dismissed = (await readTranscript(invoke, id)).find(
      (item) => item.id === reminders[0].id,
    );
    assert.equal(dismissed.state, 'resolved');
    assert.equal(dismissed.text, reminder);
    const exported = await workflow('export');
    const archived = (await readFile(exported.transcript, 'utf8'))
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    assert.equal(archived.find((item) => item.id === dismissed.id).state, 'resolved');
    await browser.refresh();
    await row().$('.thread-indicator[aria-label="Idle"]').waitForDisplayed();
    assert.equal(await $('.message.system').isExisting(), false);
    assert.equal((await invoke('snapshot')).alerts[id], undefined);
    assert.deepEqual((await record()).requests, requests);
  });

  it('loads the built-in skill and sleeps after the final reply, then wakes on a human message', async () => {
    const before = (await record()).requests.length;
    await $('[aria-label="Message"]').setValue('scheduled sleep fixture');
    await browser.keys('Enter');
    await row().$('.thread-indicator.sleeping').waitForDisplayed();
    const sleeping = await thread();
    assert.equal(sleeping.sleep.pending, false);
    assert.equal(sleeping.status, 'idle');
    assert.equal(sleeping.unread, false);
    const records = await record();
    assert.equal(records.requests.length, before + 1);
    assert.equal(records.requests.at(-1).state, 'completed');
    const items = await readTranscript(invoke, id);
    assert.ok(
      items.some(
        (item) => item.kind === 'assistant' && item.state === 'complete' && item.text.trim(),
      ),
    );
    assert.ok(items.some((item) => item.tool?.name === 'skill_use'));
    assert.ok(items.some((item) => item.tool?.name === 'sleep_thread'));
    await $('[aria-label="Message"]').setValue('Resume this thread');
    await browser.keys('Enter');
    await browser.waitUntil(async () => !(await thread()).sleep);
    await browser.waitUntil(async () => (await record()).requests.length === before + 2);
    await browser.waitUntil(async () => (await thread()).status === 'idle');
  });
});
