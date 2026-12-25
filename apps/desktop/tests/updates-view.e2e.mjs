import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';
import { hostRows } from './host-rows.mjs';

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
  if (response.error) throw new Error(response.error);
  return response.result;
}

const id = randomUUID();
const sender = randomUUID();
const create = (threadId, title) =>
  invoke('workflow', {
    threadId,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
const thread = async (threadId = id) =>
  (await invoke('snapshot')).threads.find((entry) => entry.id === threadId);
const idle = () => browser.waitUntil(async () => (await thread()).status === 'idle');
const transcriptText = () => $('.messages-content').getText();
const collapsedRows = () => $$('.collapsed-updates');
const gateUrl = (name) =>
  new globalThis.URL(`/test/gates/${name}`, process.env.RIVER_PILOT_TEST_MODEL_URL);
async function gateWaiting(name) {
  const response = await fetch(gateUrl(name), { signal: globalThis.AbortSignal.timeout(3000) });
  return (await response.json()).waiting;
}
async function release(name) {
  await browser.waitUntil(() => gateWaiting(name), { timeoutMsg: `gate ${name} never waited` });
  const released = await fetch(gateUrl(name), {
    method: 'POST',
    signal: globalThis.AbortSignal.timeout(3000),
  });
  assert.equal(released.status, 204);
}
const lastSummary = () =>
  browser.execute(() => {
    const row = [...document.querySelectorAll('.collapsed-updates')].at(-1);
    return {
      text: row?.querySelector('summary')?.textContent ?? '',
      live: row?.querySelector('summary .shimmer') !== null,
      active: row?.dataset.active ?? null,
    };
  });
/**
 * Waits until no span is opening and the element `selector` names holds still.
 * An opened span draws its events a frame or more after the click and grows to
 * them, then the transcript follows its end, a frame later again: the rows
 * around it move until both stop, and a click aimed at one meanwhile lands on
 * what took its place.
 */
const stopped = (selector) =>
  browser.waitUntil(
    () =>
      browser.executeAsync((selector, done) => {
        const opening = () =>
          [...document.querySelectorAll('.collapsed-updates')].some(
            (span) => span.getAnimations().length > 0,
          );
        window.requestAnimationFrame(() => {
          const row = document.querySelector(selector);
          if (!row || opening()) return done(false);
          const top = row.getBoundingClientRect().top;
          window.requestAnimationFrame(() =>
            window.requestAnimationFrame(() =>
              done(row.isConnected && !opening() && row.getBoundingClientRect().top === top),
            ),
          );
        });
      }, selector),
    { timeoutMsg: `${selector} never held still` },
  );
const workingSeconds = (text) => {
  const match = /Working (?:(\d+)m)?(\d+)?s?/.exec(text);
  if (!match) return NaN;
  return Number(match[1] ?? 0) * 60 + Number(match[2] ?? 0);
};

describe('Transcript spans', () => {
  it('renders the reported screenshot sequence without absorbing prose or moving calls', async () => {
    await $('.status-bar').waitForExist();
    const threadId = randomUUID();
    await create(threadId, 'Transcript order regression');
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    const fixture = JSON.parse(
      readFileSync(new globalThis.URL('./fixtures/updates-order.json', import.meta.url), 'utf8'),
    );
    const items = fixture.map((item, index) => ({
      threadId,
      state: 'complete',
      text: '',
      seq: index + 1,
      ...item,
    }));
    for (const item of items) {
      await invoke('plugin:event|emit', hostRows({ threadId, kind: 'item', item }));
    }
    await invoke(
      'plugin:event|emit',
      hostRows({
        threadId,
        kind: 'thread',
        thread: { ...(await thread(threadId)), status: 'running' },
      }),
    );
    // A thread's row change draws on the next frame: wait for the window to show it running.
    await $(`.thread-row[data-thread="${threadId}"][data-status="running"]`).waitForExist();
    await $('[data-scroll-items~="digest-fourth"]').waitForExist();
    for (const row of await collapsedRows()) {
      const members = (await row.getAttribute('data-scroll-items')).split(' ');
      if (members.includes('digest-first') || members.includes('digest-third'))
        await row.$('summary').click();
    }
    await browser.execute(() => {
      const list = document.querySelector('.messages');
      list.scrollTop = 0;
    });
    await browser.saveScreenshot('test-results/updates-order.png');
    const shape = await browser.execute(() => ({
      order: [...document.querySelectorAll('.messages-content > .message')].flatMap(
        (row) => row.dataset.scrollItems?.split(' ') ?? [row.dataset.itemId],
      ),
      hiddenProse: document.querySelectorAll('.collapsed-updates .assistant').length,
      nestedWork: document.querySelectorAll('.collapsed-updates .work-block').length,
      running: document.querySelectorAll('.collapsed-updates[data-active="true"]').length,
    }));
    assert.deepEqual(
      shape.order,
      items.map((item) => item.id),
    );
    assert.equal(shape.hiddenProse, 0);
    assert.equal(shape.nestedWork, 0);
    assert.equal(shape.running, 1);
  });
  it('keeps a live run together across invisible replies until visible progress arrives', async () => {
    await $('.status-bar').waitForExist();
    const threadId = randomUUID();
    await create(threadId, 'Silent replies');
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    await $('[aria-label="Message"]').waitForExist();
    let seq = 0;
    const emit = (item) =>
      invoke(
        'plugin:event|emit',
        hostRows({
          threadId,
          kind: 'item',
          item: { threadId, seq: ++seq, state: 'complete', text: '', ...item },
        }),
      );
    const calls = [];
    for (let run = 0; run < 5; run++) {
      if (run) await emit({ kind: 'assistant', id: `silent-${run}`, text: '\u2063', reply: true });
      for (let step = 0; step < 4; step++) {
        const id = `call-${run}-${step}`;
        calls.push(id);
        await emit({ id, kind: 'tool', tool: { name: 'read_thread', arguments: {} } });
      }
      await $(`[data-scroll-items~="${calls.at(-1)}"]`).waitForExist();
    }
    const summaries = await collapsedRows();
    assert.equal(summaries.length, 1);
    assert.deepEqual((await summaries[0].getAttribute('data-scroll-items')).split(' '), calls);
    assert.equal((await $$('.messages-content > .assistant')).length, 0);
    await emit({ id: 'progress', kind: 'assistant', text: '\u2063Visible progress', reply: true });
    await emit({ id: 'next', kind: 'tool', tool: { name: 'read_thread', arguments: {} } });
    await $('[data-scroll-items~="next"]').waitForExist();
    assert.equal((await collapsedRows()).length, 2);
    assert.ok(await $('[data-item-id="progress"]').isDisplayed());
  });

  it('folds machinery on the thread that acts for the user and keeps notifications and replies', async () => {
    await $('.status-bar').waitForExist();
    await create(id, 'Standing watch');
    await invoke('act', {
      action: { action: 'set_persistent', id, persistent: { tickSecs: 600 } },
    });
    await invoke('act', { action: { action: 'set_delegate', id, delegate: true } });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').waitForExist();

    await $('[aria-label="Message"]').setValue('updates view fixture');
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, id)).some(
          (item) => item.kind === 'assistant' && item.reply && item.state === 'complete',
        ),
      { timeout: 30000, timeoutMsg: 'the final reply was never marked' },
    );
    await idle();
    const items = await readTranscript(invoke, id);
    const notification = items.find((item) => item.notification);
    assert.ok(notification?.text.includes('The rollout finished without errors.'));
    assert.ok(
      items.find((item) => item.reply)?.text.includes('Nothing else needs your attention.'),
    );

    await create(sender, 'Peer sender');
    await invoke('act', {
      action: { action: 'create_warp', name: 'Watch', threads: [id, sender] },
    });
    await invoke('workflow', {
      threadId: sender,
      operation: 'warp',
      input: { op: 'send', thread: id, text: 'The rollout finished.' },
    });
    await browser.waitUntil(async () => {
      const current = await readTranscript(invoke, id);
      const peer = current.findIndex((item) => item.kind === 'peer');
      return (
        peer >= 0 &&
        current.slice(peer).some((item) => item.kind === 'assistant' && item.state === 'complete')
      );
    });
    await idle();

    await browser.waitUntil(async () => (await collapsedRows()).length === 4);
    const updates = await transcriptText();
    assert.ok(updates.includes('updates view fixture'), updates);
    assert.ok(updates.includes('The rollout finished without errors.'), updates);
    const latest = (await readTranscript(invoke, id)).findLast(
      (item) => item.kind === 'assistant' && item.display === 'reply' && item.text.trim(),
    );
    assert.equal(
      await browser.execute(
        () => [...document.querySelectorAll('.messages-content > .message')].at(-1)?.dataset.itemId,
      ),
      latest.id,
    );
    assert.ok(updates.includes('Checking the queue before acting.'), updates);
    assert.ok(!updates.includes('The rollout finished.'), updates);
    const summaries = await browser.execute(() =>
      [...document.querySelectorAll('.collapsed-updates > summary')].map(
        (summary) => summary.textContent,
      ),
    );
    assert.equal(summaries.length, 4, JSON.stringify(summaries));
    for (const summary of summaries) assert.match(summary, /^\d+ events?( · Worked for \S+)?$/);

    await (await collapsedRows()).at(-1).$('summary').click();
    await browser.waitUntil(async () => (await transcriptText()).includes('The rollout finished.'));
  });

  it('keeps live replies before the slow call and later digests regardless of timestamps', async () => {
    const threadId = randomUUID();
    await create(threadId, 'Live answer above the noise');
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    await invoke('act', {
      action: { action: 'send', id: threadId, prompt: 'updates live prose fixture' },
    });
    await $('button=Allow once').waitForDisplayed();
    await $('button=Allow once').click();
    await browser.waitUntil(() => gateWaiting('updates-live-tool'));
    const items = await readTranscript(invoke, threadId);
    const prose = items.filter((item) => item.kind === 'assistant' && !item.notification);
    assert.equal(prose.length, 2);
    const [narration, answer] = prose;
    assert.ok(!answer.reply);
    const notification = items.find((item) => item.notification);
    const call = items.find((item) => item.tool?.name === 'bash');
    assert.equal(call.state, 'running');
    assert.notEqual((await thread(threadId)).status, 'idle');
    const put = (item) =>
      invoke(
        'plugin:event|emit',
        hostRows({
          threadId,
          kind: 'item',
          item: { threadId, state: 'complete', at: new Date().toISOString(), ...item },
        }),
      );
    await $(`.messages-content > .message[data-item-id="${notification.id}"]`).waitForExist();
    for (let index = 0; index < 3; index++) {
      await put({
        id: `later-digest-${index}`,
        at: new Date(Date.parse(answer.at) - 60_000 - index * 1000).toISOString(),
        kind: 'peer',
        from: sender,
        peer: { kind: 'watch' },
        text: `Watched thread "Peer sender" (${sender}) replied: Check ${index + 1} passed.`,
      });
    }
    await $('[data-scroll-items~="later-digest-2"]').waitForExist();
    await browser.waitUntil(async () => (await $('.activity-timing').getText()).includes('1 tool'));
    // The line under the box is one size, and the running tools lead its timing,
    // which ends at the box's right edge: the chip comes and goes moving nothing.
    const foot = await browser.execute(() => {
      const row = document.querySelector('.composer-foot');
      // A DOMRect does not survive WebDriver's serialization; its edges do.
      const edges = (element) => {
        const { left, right } = element.getBoundingClientRect();
        return { left, right };
      };
      const text = row.querySelectorAll('.composer-hint > *, kbd, .activity-timing > *, button');
      return {
        sizes: [...new Set([...text].map((node) => window.getComputedStyle(node).fontSize))],
        chip: edges(row.querySelector('.running-count')),
        lastStep: edges(row.querySelector('.last-step')),
        timing: edges(row.querySelector('.activity-timing')),
        row: edges(row),
      };
    });
    assert.equal(foot.sizes.length, 1, JSON.stringify(foot));
    assert.ok(foot.chip.right <= foot.lastStep.left, JSON.stringify(foot));
    assert.ok(Math.abs(foot.timing.right - foot.row.right) < 1, JSON.stringify(foot));
    await browser.execute(() => {
      const list = document.querySelector('.messages');
      list.scrollTop = list.scrollHeight;
    });
    await browser.saveScreenshot('test-results/updates-live.png');
    const shape = await browser.execute((answerId) => {
      const blocks = [...document.querySelectorAll('.messages-content > .message')];
      const reply = document.querySelector(
        `.messages-content > .message[data-item-id="${answerId}"]`,
      );
      const span = [...document.querySelectorAll('.collapsed-updates')].at(-1);
      const viewport = document.querySelector('.messages');
      const bottom = viewport.scrollTop;
      reply?.scrollIntoView({ block: 'nearest' });
      const list = viewport.getBoundingClientRect();
      const bounds = reply?.getBoundingClientRect();
      const position = reply ? window.getComputedStyle(reply).position : '';
      viewport.scrollTop = bottom;
      return {
        order: blocks.flatMap((row) => row.dataset.scrollItems?.split(' ') ?? [row.dataset.itemId]),
        activeCount: document.querySelectorAll('.collapsed-updates[data-active="true"]').length,
        items: [...document.querySelectorAll('.collapsed-updates')].flatMap(
          (row) => row.dataset.scrollItems?.split(' ') ?? [],
        ),
        active: span.dataset.active,
        shimmer: !!span.querySelector('summary .shimmer'),
        reachable: !!bounds && bounds.bottom <= list.bottom + 1 && bounds.top >= list.top - 1,
        pinned: position === 'sticky' || position === 'fixed',
        beforeFooter:
          !!reply &&
          !!(
            reply.compareDocumentPosition(document.querySelector('.activity-timing')) &
            window.Node.DOCUMENT_POSITION_FOLLOWING
          ),
      };
    }, answer.id);
    assert.equal(answer.display, 'reply');
    assert.equal(narration.display, 'reply');
    assert.deepEqual(shape.order, [
      ...items.map((item) => item.id),
      'later-digest-0',
      'later-digest-1',
      'later-digest-2',
    ]);
    assert.equal(shape.activeCount, 1);
    assert.ok(!shape.items.includes(narration.id), JSON.stringify(shape));
    for (const id of [call.id, 'later-digest-0', 'later-digest-1', 'later-digest-2'])
      assert.ok(shape.items.includes(id), JSON.stringify(shape));
    assert.ok(!shape.items.includes(answer.id), JSON.stringify(shape));
    assert.ok(!shape.items.includes(notification.id), JSON.stringify(shape));
    assert.equal(shape.active, 'true');
    assert.equal(shape.shimmer, true);
    assert.equal(shape.reachable, true);
    assert.equal(shape.pinned, false);
    assert.equal(shape.beforeFooter, true);
    const callSpan = `.collapsed-updates[data-scroll-items~="${call.id}"]`;
    const digestSpan = '.collapsed-updates[data-scroll-items~="later-digest-0"]';
    await $(`${callSpan} > summary`).click();
    await $(`${callSpan} [data-call-id="${call.id}"][aria-busy="true"]`).waitForExist();
    await stopped(`${digestSpan} > summary`);
    await $(`${digestSpan} > summary`).click();
    await browser.waitUntil(async () => (await $$(`${digestSpan} .peer-row`)).length === 3, {
      timeoutMsg: 'the digest span never showed its three digests',
    });
    assert.equal((await $$('.collapsed-updates .work-block')).length, 0);
    await put({ ...narration, display: 'background' });
    const background = $(`.collapsed-updates[data-scroll-items~="${narration.id}"]`);
    await background.waitForExist();
    await stopped(`.collapsed-updates[data-scroll-items~="${narration.id}"] > summary`);
    await background.$('summary').click();
    await background.$(`.message.assistant[data-item-id="${narration.id}"]`).waitForExist();
    const styles = await browser.execute(
      (narrationId, answerId) => {
        const narration = document.querySelector(
          `.collapsed-updates .message.assistant[data-item-id="${narrationId}"]`,
        );
        const reply = document.querySelector(
          `.messages-content > .message.assistant[data-item-id="${answerId}"]`,
        );
        const style = (element) => {
          const computed = window.getComputedStyle(element.querySelector('.markdown'));
          return {
            color: computed.color,
            fontSize: computed.fontSize,
            lineHeight: computed.lineHeight,
          };
        };
        return {
          paragraphs: narration.querySelectorAll('p').length,
          narration: style(narration),
          reply: style(reply),
        };
      },
      narration.id,
      answer.id,
    );
    assert.equal(styles.paragraphs, 3);
    assert.deepEqual(styles.narration, styles.reply);
    await browser.saveScreenshot('test-results/updates-live-expanded.png');
    const order = await browser.execute(() =>
      [...document.querySelectorAll('.messages-content > .message')].flatMap(
        (item) => item.dataset.scrollItems?.split(' ') ?? [item.dataset.itemId],
      ),
    );
    assert.ok(order.indexOf(answer.id) < order.indexOf(call.id));
    assert.ok(order.indexOf(call.id) < order.indexOf('later-digest-0'));
    assert.equal(order.at(-1), 'later-digest-2');
    assert.equal(await gateWaiting('updates-live-tool'), true);
    await release('updates-live-tool');
    await release('updates-live-final');
    await browser.waitUntil(async () => (await thread(threadId)).status === 'idle');
    const final = (await readTranscript(invoke, threadId)).findLast((item) => item.reply);
    assert.ok(final);
    await $(`.messages-content > .message[data-item-id="${final.id}"]`).waitForDisplayed();
    await $(`.messages-content > .message[data-item-id="${answer.id}"]`).waitForExist();
  });

  it('keeps a streamed host call Working across a newer user message until its result arrives', async () => {
    const threadId = randomUUID();
    await create(threadId, 'Pending scratchpad');
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    await invoke('act', {
      action: { action: 'send', id: threadId, prompt: 'pending scratchpad fixture' },
    });
    await browser.waitUntil(() => gateWaiting('pending-scratchpad'));
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, threadId)).some((item) => item.tool?.name === 'scratchpad'),
    );
    const call = (await readTranscript(invoke, threadId)).find(
      (item) => item.tool?.name === 'scratchpad',
    );
    assert.equal(call.kind, 'tool');
    assert.equal(call.state, 'running');
    assert.equal(call.tool.output, undefined);
    await invoke('act', {
      action: {
        action: 'send',
        delivery: 'steer',
        id: threadId,
        prompt: 'pending scratchpad followup',
      },
    });
    const followup = async () =>
      (await readTranscript(invoke, threadId)).find(
        (item) => item.kind === 'user' && item.text === 'pending scratchpad followup',
      );
    await browser.waitUntil(async () => !!(await followup()));
    await $(`.messages-content > .message[data-item-id="${(await followup()).id}"]`).waitForExist();
    const block = `.collapsed-updates[data-scroll-items~="${call.id}"]`;
    const summary = () => $(`${block} > summary`);
    await browser.waitUntil(async () => (await summary().getText()).includes('Working'));
    assert.equal(await $(`${block} > summary .shimmer`).isExisting(), true);
    await summary().click();
    const step = `[data-call-id="${call.id}"]`;
    await $(`${step}[aria-busy="true"]`).waitForExist();
    assert.equal(await $(`${step} > summary .shimmer`).isExisting(), true);
    assert.equal(await $(`.work-block[data-running-calls~="${call.id}"]`).isExisting(), true);
    const elapsed = await $(`${step} .trace-time`).getText();
    await browser.waitUntil(async () => (await $(`${step} .trace-time`).getText()) !== elapsed, {
      timeout: 5000,
    });
    await release('pending-scratchpad');
    await browser.waitUntil(
      async () =>
        (await readTranscript(invoke, threadId)).find((item) => item.id === call.id)?.state ===
        'complete',
    );
    const done = (await readTranscript(invoke, threadId)).find((item) => item.id === call.id);
    assert.equal(JSON.parse(done.tool.output).revision, 1);
    assert.equal((await thread(threadId)).scratchpad, 'Pending work verified.');
    await browser.waitUntil(async () => (await summary().getText()).includes('Worked for'));
    assert.equal(await $(`${block} > summary .shimmer`).isExisting(), false);
    assert.equal(await $(`${block} .work-block`).isExisting(), false);
    await $(`${step}[aria-busy="false"]`).waitForExist();
    assert.equal(await $(`${step} > summary .shimmer`).isExisting(), false);
    assert.equal(await $(`.work-block[data-running-calls~="${call.id}"]`).isExisting(), false);
    await release('pending-scratchpad-result');
    await browser.waitUntil(async () => (await thread(threadId)).status === 'idle');
  });

  it('keeps the collapsed Working row alive with a ticking timer and the latest call heading', async () => {
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await browser.waitUntil(async () => (await collapsedRows()).length > 0);
    const before = (await collapsedRows()).length;

    await $('[aria-label="Message"]').setValue('gated fixture live-row');
    await $('button[aria-label="Send"]').click();
    await release('live-row');
    await browser.waitUntil(async () => (await collapsedRows()).length > before);
    await browser.waitUntil(async () => (await lastSummary()).live, {
      timeoutMsg: 'the active collapsed row never showed the live class',
    });
    const heading = /^\d+ events? · Working( \S+)? · Read(ing)? · thread record$/;
    await browser.waitUntil(async () => heading.test((await lastSummary()).text), {
      timeoutMsg: 'the active collapsed row never showed its latest call heading',
    });
    const first = await lastSummary();
    assert.equal(first.active, 'true', JSON.stringify(first));
    await browser.waitUntil(
      async () => workingSeconds((await lastSummary()).text) >= workingSeconds(first.text) + 1,
      { timeout: 5000, timeoutMsg: 'the Working timer never advanced' },
    );
    const later = await lastSummary();
    assert.equal(later.live, true, JSON.stringify(later));

    await release('live-row');
    await idle();
    await browser.waitUntil(async () => !(await lastSummary()).live);
    const settled = await lastSummary();
    assert.equal(settled.active, null, JSON.stringify(settled));
    assert.match(settled.text, /^\d+ events? · Worked for \S+$/, settled.text);
  });

  it('shows Working below the waiting message after a file write is approved', async () => {
    const threadId = randomUUID();
    const setEdits = (edits) =>
      invoke('act', { action: { action: 'set_config', patch: { policy: { edits } } } });
    const previous = (await invoke('snapshot')).config.policy.edits;
    await setEdits('ask');
    try {
      await create(threadId, 'Approve a file');
      await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
      await invoke('act', {
        action: { action: 'send', id: threadId, prompt: 'write approval fixture' },
      });
      await $('button=Allow once').waitForDisplayed();
      await $('.message.assistant [aria-label="Fork from this message"]').waitForExist();
      await $('button=Allow once').click();
      await browser.waitUntil(() => gateWaiting('write-reply'));
      const working = $('.status-slot [data-status-current="working"]');
      await working.waitForDisplayed();
      await release('write-reply');
      await browser.waitUntil(async () => (await thread(threadId)).status === 'idle');
      await working.waitForExist({ reverse: true });
    } finally {
      await setEdits(previous);
    }
  });
});
