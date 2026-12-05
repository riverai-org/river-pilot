import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedLongTranscript } from './transcript-fixture.mjs';
import { readTranscript } from './transcript.mjs';
import { hostRow } from './host-rows.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(result.error, undefined);
  return result.value;
}

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: {
      title,
      cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      model: 'gpt-5.5',
      effort: 'high',
    },
  });
  const row = $(`button.thread-select*=${title}`);
  await row.waitForDisplayed();
  await row.click();
  await $('[aria-label="Message"]').waitForDisplayed();
  await $('.messages[data-history-loaded="true"]').waitForExist();
  return id;
}

async function enter(text) {
  if (text) await $('[aria-label="Message"]').setValue(text);
  return browser.executeAsync((done) => {
    const submitted = document.querySelector('[aria-label="Message"]').value;
    const started = window.performance.now();
    document.querySelector('[aria-label="Message"]').dispatchEvent(
      new window.KeyboardEvent('keydown', {
        key: 'Enter',
        bubbles: true,
      }),
    );
    const channel = new window.MessageChannel();
    const check = () => {
      const row = [...document.querySelectorAll('.message.user')].find((row) =>
        row.textContent.includes(submitted),
      );
      const elapsed = window.performance.now() - started;
      if (row || elapsed > 250) {
        const rect = row?.getBoundingClientRect();
        const viewport = row?.closest('.messages')?.getBoundingClientRect();
        channel.port1.close();
        channel.port2.close();
        done({
          elapsed: window.performance.now() - started,
          visible:
            !!rect?.height &&
            (!viewport || (rect.top >= viewport.top && rect.bottom <= viewport.bottom)),
          text: row?.closest('.pending-submission')?.textContent ?? row?.textContent,
          input: document.querySelector('[aria-label="Message"]').value,
        });
      } else channel.port2.postMessage(null);
    };
    channel.port1.onmessage = check;
    channel.port2.postMessage(null);
  });
}

/** Holds outbox deliveries in the app until `releaseSends`. */
const gateSends = (params) => invoke('backend', { method: 'test_compose_gate', params });
const holdSends = () => gateSends({ hold: true });
const heldSends = async () => (await gateSends({})).held;
const releaseSends = (fail = false) =>
  gateSends(fail ? { refuse: 'Injected submission failure', hold: false } : { hold: false });

/** The composer empties once the message is durable in the outbox, and not before. */
async function composerCleared(text) {
  await browser.waitUntil(async () => (await $('[aria-label="Message"]').getValue()) === '', {
    timeoutMsg: 'The composer kept the sent text after the outbox took it',
  });
  const { pending } = await invoke('compose_load');
  assert.ok(
    pending.some((message) => message.prompt === text),
    `The composer emptied before the outbox held "${text}": ${JSON.stringify(pending)}`,
  );
}

async function localDraft(id) {
  const { drafts } = await invoke('compose_load');
  return drafts.find((draft) => draft.threadId === id)?.text;
}

/**
 * The user messages on the newest page of a thread's transcript, oldest first. A thread with a
 * long history is read one page, not all of it, so a send is checked at the cost of one page.
 */
async function latestUserTexts(id) {
  const page = await invoke('transcript_page', { threadId: id });
  assert.equal(page.threadId, id);
  return page.items.filter((item) => item.kind === 'user').map((item) => item.text);
}

async function waitForAccepted(id, count = 1) {
  await browser.waitUntil(async () => {
    const items = await readTranscript(invoke, id);
    return items.filter((item) => item.kind === 'user').length >= count;
  });
  await browser.waitUntil(async () => (await $$('.pending-submission')).length === 0);
}

describe('Immediate interaction feedback', () => {
  for (const method of ['Enter', 'Send']) {
    it(`restores a retired thread when submitting with ${method}`, async () => {
      const id = await create(`Retired send via ${method}`);
      await invoke('act', {
        action: { action: 'save_draft', id, draft: 'Saved draft', scroll: null },
      });
      await invoke('act', {
        action: { action: 'set_placement', id, placement: 'retired' },
      });
      await $('[aria-label="Message"]').setValue('Continue the retired conversation');
      await holdSends();
      try {
        if (method === 'Enter') {
          const feedback = await enter('');
          assert.ok(feedback.visible);
          await composerCleared('Continue the retired conversation');
        } else {
          await $('button[aria-label="Send"]').click();
          await $('.pending-submission').waitForDisplayed();
        }
        await browser.waitUntil(async () => (await heldSends()) === 1);
        assert.equal(
          (await invoke('snapshot')).threads.find((thread) => thread.id === id).placement,
          'retired',
        );
      } finally {
        await releaseSends();
      }
      await waitForAccepted(id);
      assert.equal(
        (await invoke('snapshot')).threads.find((thread) => thread.id === id).placement,
        'active',
      );
      await $(`button.thread-select*=Retired send via ${method}`).waitForDisplayed();
      assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
    });
  }

  it('shows the submitted text before the host or agent startup can respond', async () => {
    const id = await create('Instant send with history');
    seedLongTranscript(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await browser.waitUntil(
      async () => {
        const loaded = await browser.execute(
          () => document.querySelectorAll('.messages .message.user').length === 200,
        );
        if (loaded) return true;
        await browser.execute(() => {
          const viewport = document.querySelector('.messages');
          viewport.scrollTop = 0;
          viewport.dispatchEvent(new Event('scroll'));
          viewport.dispatchEvent(new window.WheelEvent('wheel', { deltaY: -100, bubbles: true }));
        });
        return false;
      },
      { timeout: 30000, timeoutMsg: 'The full send-feedback transcript did not load' },
    );
    await browser.execute(() => {
      const messages = document.querySelector('.messages');
      messages.scrollTop = messages.scrollHeight;
    });
    const samples = [];
    for (let index = 0; index < 5; index++) {
      const text = `Submission ${index}`;
      await holdSends();
      try {
        await $('[aria-label="Message"]').setValue(text);
        const sample = await enter();
        assert.equal(sample.visible, true, JSON.stringify(sample));
        await composerCleared(text);
        assert.match(sample.text, new RegExp(text));
        samples.push(sample.elapsed);
        // Held in the outbox, it is not in the transcript yet: the last message there is the one
        // before it.
        const held = await latestUserTexts(id);
        assert.equal(held.at(-1), index ? `Submission ${index - 1}` : 'Inspect result 199');
        assert.ok(!held.includes(text), JSON.stringify(held));
      } finally {
        await releaseSends();
      }
      await browser.waitUntil(async () => (await latestUserTexts(id)).at(-1) === text, {
        timeoutMsg: `"${text}" did not reach the transcript once released`,
      });
      await browser.waitUntil(async () => (await $$('.pending-submission')).length === 0);
      assert.equal(await $$('.messages .message.user').length, 201 + index);
      await invoke('act', { action: { action: 'stop', id } });
    }
    await writeFile('test-results/send-feedback.json', JSON.stringify(samples));
  });

  it('retains in-flight submissions across thread switches and reconciles by ID', async () => {
    const other = 'Send switch other';
    await create(other);
    const title = 'Send switch pending';
    const id = await create(title);
    await holdSends();
    try {
      assert.equal((await enter('Keep my pending message')).visible, true);
      await browser.waitUntil(async () => (await heldSends()) === 1, {
        timeoutMsg: 'Submission did not reach the held delivery',
      });
      const request = await $('.pending-submission').getAttribute('data-pending-id');
      const footer = await browser.execute(() => {
        const article = document.querySelector('.message.pending-submission');
        const meta = article?.querySelector(':scope > .message-meta');
        if (!article || !meta) return null;
        const box = article.getBoundingClientRect();
        const rect = meta.getBoundingClientRect();
        return {
          anchored: meta.offsetParent === article,
          inside:
            rect.left >= box.left - 1 &&
            rect.right <= box.right + 1 &&
            rect.top >= box.top - 1 &&
            rect.bottom <= box.bottom + 1,
        };
      });
      assert.deepEqual(
        footer,
        { anchored: true, inside: true },
        'a pending message keeps its time and copy button inside its own box',
      );
      await $(`button.thread-select*=${other}`).click();
      assert.equal(await $('.pending-submission').isExisting(), false);
      await $(`button.thread-select*=${title}`).click();
      assert.equal(await $('.pending-submission').getAttribute('data-pending-id'), request);
      await releaseSends();
      await waitForAccepted(id);
      const users = (await readTranscript(invoke, id)).filter(
        (item) => item.threadId === id && item.kind === 'user',
      );
      assert.equal(users.length, 1);
      assert.equal(users[0].id, request);
      assert.equal(await $$('.messages .message.user').length, 1);
    } finally {
      await releaseSends();
    }
    await invoke('act', { action: { action: 'stop', id } });
  });

  it('keeps a failed message and its attachments until Retry, beside a newer draft', async () => {
    const id = await create('Failed send recovery');
    await browser.execute(() => {
      const files = new DataTransfer();
      files.items.add(
        new window.File(['Retain this attachment'], 'recover.txt', { type: 'text/plain' }),
      );
      const input = document.querySelector('.composer input[type="file"]');
      input.files = files.files;
      input.dispatchEvent(new Event('change', { bubbles: true }));
    });
    await $('[aria-label="Remove attachment recover.txt"]').waitForDisplayed();
    // The text goes after the picked file's link: deleting a file's last link
    // takes the file out of the message.
    await browser.execute(() => {
      const input = document.querySelector('[aria-label="Message"]');
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
    });
    await $('[aria-label="Message"]').addValue('Recover this failed submission');
    await holdSends();
    try {
      assert.equal((await enter()).visible, true);
      await browser.waitUntil(async () => (await heldSends()) > 0);
      await $('[aria-label="Message"]').setValue('A newer unsent draft');
      await releaseSends(true);
      await $('.pending-send-error').waitForDisplayed();
      assert.equal(await $('[aria-label="Message"]').getValue(), 'A newer unsent draft');
      await browser.waitUntil(async () => (await localDraft(id)) === 'A newer unsent draft');
      const previous = await browser.execute(() => window.performance.timeOrigin);
      await browser.refresh();
      await browser.waitUntil(async () =>
        browser.execute(
          (previous) =>
            window.performance.timeOrigin !== previous &&
            !!document.querySelector('.pending-send-error'),
          previous,
        ),
      );
      assert.equal(await $('[aria-label="Message"]').getValue(), 'A newer unsent draft');
      const request = await $('.pending-submission').getAttribute('data-pending-id');
      await $('.pending-send-error').$('button=Retry').click();
      await waitForAccepted(id);
      const users = (await readTranscript(invoke, id)).filter((item) => item.kind === 'user');
      assert.equal(users.length, 1);
      assert.equal(users[0].id, request);
      const [file] = users[0].attachments ?? [];
      assert.equal(file?.name, 'recover.txt');
      assert.ok(users[0].text.endsWith('Recover this failed submission'), users[0].text);
      assert.ok(users[0].text.includes(`(<${file.path}>)`), users[0].text);
      assert.equal(await $('[aria-label="Message"]').getValue(), 'A newer unsent draft');
    } finally {
      await releaseSends();
    }
    await invoke('act', { action: { action: 'stop', id } });
  });

  for (const delivery of ['now', 'steer']) {
    it(`acknowledges a new ${delivery} request only after backend delivery`, async () => {
      const id = await create(`New acknowledgement ${delivery}`);
      await enter('slow original task');
      await waitForAccepted(id);
      const request = randomUUID();
      const result = await invoke('backend', {
        method: 'test_delivery_acknowledgement',
        params: {
          action: 'send',
          id,
          request,
          delivery,
          prompt: 'Wait for backend acknowledgement',
          skills: [],
          attachments: [],
        },
      });
      assert.equal(result.completedBeforeRelease, false);
      await browser.waitUntil(async () => {
        const items = await readTranscript(invoke, id);
        return items.some((item) => item.id === request && item.kind === 'user');
      });
      await invoke('act', { action: { action: 'kill_thread', id } });
    });
  }

  it('keeps an open plan visible across a thread switch and a failed refresh without the plans index', async () => {
    const title = 'Cached active plan';
    const id = await create(title);
    const result = await invoke('workflow', {
      threadId: id,
      operation: 'create_plan',
      input: {
        name: 'Cached document',
        overview: 'Keep the active tab visible',
        plan: '# Keep this plan visible\n\nCached plan body.',
        todos: [],
      },
    });
    assert.ok(result);
    await $('.plan-preview h1').waitForDisplayed();
    assert.match(await $('.plan-preview').getText(), /Cached plan body/);
    await create('Plan cache other');
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('workflow', 'ipc');
      const held = [];
      let failing = false;
      const failure = () => {
        window.planCacheGate.failed++;
        return new window.Response(JSON.stringify('Injected plan refresh failure'), {
          headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'error' },
        });
      };
      window.fetch = (input, options) => {
        if (input === url && JSON.parse(options.body).operation === 'plans')
          window.planCacheGate.index++;
        if (input === url && JSON.parse(options.body).operation === 'plan')
          return failing
            ? Promise.resolve(failure())
            : new Promise((resolve) => held.push({ input, options, resolve }));
        return original(input, options);
      };
      window.planCacheGate = {
        held,
        failed: 0,
        index: 0,
        fail() {
          failing = true;
          for (const request of held.splice(0)) request.resolve(failure());
          return this.failed;
        },
        release() {
          window.fetch = original;
          for (const request of held.splice(0))
            request.resolve(original(request.input, request.options));
        },
      };
    });
    try {
      await $(`button.thread-select*=${title}`).click();
      await $('.plan-preview').waitForDisplayed();
      assert.match(await $('.plan-preview').getText(), /Cached plan body/);
      assert.equal(await $('p=Loading plan…').isExisting(), false);
      await invoke('workflow', {
        threadId: id,
        operation: 'update_plan',
        input: {
          id: result.id,
          revision: result.revision,
          name: 'Cached document',
          overview: 'Keep the active tab visible',
          plan: '# Updated plan\n\nFresh plan body.',
        },
      });
      await browser.waitUntil(async () =>
        browser.execute(() => window.planCacheGate.held.length > 0),
      );
      const failed = await browser.execute(() => window.planCacheGate.fail());
      await $('.workspace-panel:not([hidden]) > [role="alert"]').waitForDisplayed();
      assert.match(await $('.plan-preview').getText(), /Cached plan body/);
      await invoke(
        'plugin:event|emit',
        hostRow('artifacts', result.id, id, { id: result.id, body: {} }),
      );
      await browser.waitUntil(() =>
        browser.execute((failed) => window.planCacheGate.failed > failed, failed),
      );
      assert.match(await $('.plan-preview').getText(), /Cached plan body/);
      await browser.execute(() => window.planCacheGate.release());
      await invoke(
        'plugin:event|emit',
        hostRow('artifacts', result.id, id, { id: result.id, body: {} }),
      );
      await browser.waitUntil(async () =>
        (await $('.plan-preview').getText()).includes('Fresh plan body'),
      );
      assert.equal(await $('.workspace-panel:not([hidden]) > [role="alert"]').isExisting(), false);
      assert.equal(
        await browser.execute(() => window.planCacheGate.index),
        0,
        'an open plan never downloads the plans index',
      );
    } finally {
      await browser.execute(() => window.planCacheGate.release());
    }
  });
});
