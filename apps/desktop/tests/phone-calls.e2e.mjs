import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { after, before, describe, it } from 'mocha';
import { pairFakePhone, readPairingLink } from './fake-phone.mjs';
import { setTheme } from './theme.mjs';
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
  if (response.error) throw new Error(response.error);
  return response.result;
}

const backend = (method, params = {}) => invoke('backend', { method, params });

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE, model: 'gpt-5.5', effort: 'high' },
  });
  await $(`button.thread-select*=${title}`).waitForDisplayed();
  return id;
}

const idle = (id) =>
  browser.waitUntil(
    async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id)?.status === 'idle',
    { timeoutMsg: `thread ${id} never went idle` },
  );

// A phone paired the way Settings → Phones pairs one over Iroh: version 2
// link on loopback with no relays or lookup, six-digit Allow confirmation,
// then live RPC calls and events over `river-pilot/phone/1`.
describe('a phone connected straight to River Pilot', () => {
  let phone;
  before(async () => {
    await $('.status-bar').waitForExist();
    // Dismiss the first-run setup wizard so the thread sidebar is visible for `create()`.
    await backend('dismiss_welcome');
    await browser.refresh();
    await $('.status-bar').waitForExist();
    // Port 0 asks the Iroh endpoint to bind an ephemeral UDP port on loopback.
    await invoke('act', {
      action: {
        action: 'set_config',
        patch: {
          connections: {
            phones: true,
            relays: 'none',
            lookup: 'none',
            listen: ['127.0.0.1'],
            port: 0,
            portMapping: false,
          },
        },
      },
    });
    let port = 0;
    await browser.waitUntil(
      async () => {
        const { endpoint } = await backend('phones');
        if (endpoint?.state === 'ready' && endpoint.port > 0) {
          port = endpoint.port;
          return true;
        }
        return false;
      },
      { timeoutMsg: 'the Iroh phone endpoint never became ready on 127.0.0.1' },
    );
    const { link, offer } = await backend('phone_pair');
    const parsed = readPairingLink(link);
    assert.equal(parsed.version, '2');
    assert.deepEqual(parsed.relays, []);
    assert.ok(
      parsed.addrs.includes(`127.0.0.1:${port}`),
      JSON.stringify({ ...parsed, code: '<redacted>' }),
    );

    let checkedDigits = '';
    phone = await pairFakePhone(link, {
      name: 'E2E phone',
      model: 'E2E Phone',
      os: 'TestOS 1',
      appVersion: '1.4',
      approve: async ({ digits }) => {
        assert.match(digits, /^\d{6}$/, `expected six check digits, got ${digits}`);
        let waiting;
        await browser.waitUntil(
          async () => {
            const state = await backend('phone_pair_state', { offer });
            if (state.state === 'awaitingApproval') {
              waiting = state;
              return true;
            }
            return false;
          },
          { timeoutMsg: 'the daemon never entered awaitingApproval for the pairing offer' },
        );
        assert.equal(waiting.digits, digits, 'daemon and phone six-digit check must match');
        assert.equal(waiting.name, 'E2E phone');
        assert.equal(waiting.model, 'E2E Phone');
        assert.ok(waiting.attempt, 'awaitingApproval must carry an attempt id');
        checkedDigits = digits;
        await backend('phone_allow', { attempt: waiting.attempt });
      },
    });
    assert.match(checkedDigits, /^\d{6}$/);
    assert.deepEqual(await backend('phone_pair_state', { offer }), {
      state: 'paired',
      device: phone.device,
      name: 'E2E phone',
    });
    // `record_open` writes `lastPath` and device metadata in `spawn_blocking`
    // right beside `Welcome`, so poll briefly until the row catches up.
    let lastPhones = [];
    await browser.waitUntil(
      async () => {
        const { phones } = await backend('phones');
        lastPhones = phones;
        return phones.some(
          (paired) =>
            paired.id === phone.device &&
            paired.connected &&
            paired.path === 'direct' &&
            paired.model === 'E2E Phone' &&
            paired.os === 'TestOS 1' &&
            paired.appVersion === '1.4',
        );
      },
      { timeoutMsg: 'paired phone never reported direct path and device metadata' },
    );
    assert.ok(
      lastPhones.some((paired) => paired.id === phone.device && paired.path === 'direct'),
      JSON.stringify(lastPhones),
    );
  });
  after(async () => {
    await phone?.close();
  });

  it('accepts older single-answer clients and advertises atomic batch answers', async () => {
    const snapshot = await phone.call('snapshot');
    assert.equal(snapshot.type, 'result', JSON.stringify(snapshot));
    assert.equal(snapshot.result.capabilities.questionBatches, true);
    const threadId = await create('Phone question');
    const { needs } = await invoke('workflow', {
      threadId,
      operation: 'ask_question',
      input: { questions: [{ question: 'Question 1' }] },
    });
    const id = needs[0].questionId;
    const answer = { selected: [], text: 'Answer from phone' };
    const legacy = await phone.call('answer_question', { threadId, id, answer });
    assert.equal(legacy.type, 'result', JSON.stringify(legacy));
    const resolved = (await readTranscript(invoke, threadId)).find((item) => item.id === id);
    assert.equal(resolved.state, 'resolved');
    assert.deepEqual(
      resolved.request.questions.map((question) => question.answer),
      [answer],
    );
    await idle(threadId);
  });

  it('answers calls, refuses desktop-only actions, and sends no notification', async () => {
    const title = 'Phone call fixture';
    const id = await create(title);
    await invoke('act', { action: { action: 'select_thread', id: null } });

    const snapshot = await phone.call('snapshot');
    assert.equal(snapshot.type, 'result');
    assert.ok(snapshot.result.threads.some((thread) => thread.id === id));
    assert.ok(Array.isArray(snapshot.result.warps));
    assert.equal(snapshot.result.config, undefined, 'the phone never receives desktop config');

    const registration = await phone.call('push_register', {
      token: 'abcd1234',
      environment: 'sandbox',
    });
    assert.equal(registration.type, 'error', 'River Pilot registers no phone for pushes');

    const denied = await phone.call('act', { action: { action: 'select_thread', id } });
    assert.equal(denied.type, 'error');
    assert.match(denied.error, /desktop-only/);

    assert.equal(snapshot.result.capabilities.models, true);
    const models = await phone.call('models');
    assert.equal(models.type, 'result', JSON.stringify(models));
    assert.ok(models.result.models.some((model) => model.id === 'openai/gpt-5.5'));
    assert.equal(typeof models.result.defaultModel, 'string');
    assert.equal(models.result.openai, undefined, 'the catalog carries no endpoint settings');
    const changed = await phone.call('act', {
      action: { action: 'set_model', id, model: 'gpt-6-astra', effort: 'low', window: 0 },
    });
    assert.equal(changed.type, 'result', JSON.stringify(changed));
    const after = (await invoke('snapshot')).threads.find((thread) => thread.id === id);
    assert.equal(after.model, 'openai/gpt-6-astra');
    assert.equal(after.effort, 'low');

    const sent = await phone.call('act', {
      action: {
        action: 'send',
        id,
        request: randomUUID(),
        prompt: 'phone call fixture',
        skills: [],
        attachments: [],
      },
    });
    assert.equal(sent.type, 'result', JSON.stringify(sent));
    await phone.next(
      'its own message as a live event',
      (frame) =>
        frame.type === 'event' &&
        frame.event === 'river-pilot-event' &&
        frame.payload.threadId === id &&
        frame.payload.kind === 'item' &&
        frame.payload.item?.kind === 'user' &&
        frame.payload.item.text.includes('phone call fixture'),
    );
    const completion = await phone.next(
      'completion status',
      (frame) =>
        frame.type === 'event' &&
        frame.event === 'river-pilot-event' &&
        frame.payload.threadId === id &&
        frame.payload.kind === 'status' &&
        frame.payload.completionReplyId,
    );
    assert.equal(completion.payload.status, 'idle');
    const transcript = await readTranscript(invoke, id);
    const replies = transcript.filter((item) => item.kind === 'assistant');
    assert.equal(replies.length, 1);
    assert.equal(completion.payload.completionReplyId, replies[0].id);
    assert.equal(
      phone.frames.some(
        (frame) =>
          frame.type === 'event' &&
          frame.payload?.threadId === id &&
          frame.payload.kind === 'notification',
      ),
      false,
    );
    assert.ok(
      transcript.some((item) => item.kind === 'user' && item.text.includes('phone call fixture')),
      'the message lands in the desktop transcript',
    );
  });

  it('lists the paired phone directly under top-level Settings → Phones', async () => {
    await browser.executeAsync((done) =>
      window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
    );
    await $('.settings-window').waitForDisplayed();
    assert.equal(await $('.settings-nav').$('button=Connections').isExisting(), false);
    const phonesNav = $('.settings-nav').$('button=Phones');
    await phonesNav.waitForDisplayed();
    await phonesNav.click();
    assert.equal(await phonesNav.getAttribute('aria-pressed'), 'true');
    assert.equal(await $('.settings-head h3').getText(), 'Phones');
    const pairedRow = $('.phone-list li');
    await pairedRow.waitForDisplayed({ timeout: 10_000 });
    assert.ok((await pairedRow.getText()).includes('E2E phone'));
    if (process.env.RIVER_PILOT_TEST_RESULTS) {
      for (const theme of ['light', 'dark']) {
        await setTheme(theme);
        await browser.saveScreenshot(
          join(process.env.RIVER_PILOT_TEST_RESULTS, `phones-settings-${theme}.png`),
        );
      }
      await setTheme('light');
    }
    await browser.keys('Escape');
    await $('.settings-window').waitForExist({ reverse: true });
  });
});
