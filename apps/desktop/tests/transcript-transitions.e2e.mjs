import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { hostRows } from './host-rows.mjs';
import { openSpans } from './transcript.mjs';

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

/** The host frame for `payload`: a status change is the thread's row with that status. */
async function hostFrame(threadId, payload) {
  if (payload.kind !== 'status') return hostRows({ threadId, ...payload });
  const thread = (await invoke('snapshot')).threads.find((thread) => thread.id === threadId);
  return hostRows({ threadId, kind: 'thread', thread: { ...thread, status: payload.status } });
}

async function transition(threadId, payload) {
  const host = await hostFrame(threadId, payload);
  return browser.executeAsync(
    async (threadId, host, done) => {
      const samples = [];
      const sample = () => {
        const viewport = document.querySelector('.messages');
        const row = document.querySelector('.work-block');
        const line =
          document.querySelector('.reasoning-trace summary') ??
          row?.querySelector('summary') ??
          document.querySelector('.activity-line');
        const answer = document.querySelector('.message.assistant');
        return {
          scroll: viewport.scrollTop,
          viewport: viewport.clientHeight,
          below: viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight,
          composer: document.querySelector('.composer')?.getBoundingClientRect().height,
          height: document.querySelector('.messages-content').getBoundingClientRect().height,
          label: line?.textContent,
          line: line?.getBoundingClientRect().top,
          answer: answer?.getBoundingClientRect().top,
        };
      };
      samples.push(sample());
      try {
        await window.__TAURI__.event.emit(host.event, host.payload);
        const frame = () => {
          samples.push(sample());
          if (samples.length < 25) window.requestAnimationFrame(() => window.setTimeout(frame, 0));
          else done({ samples });
        };
        window.requestAnimationFrame(() => window.setTimeout(frame, 0));
      } catch (error) {
        done({ error: String(error) });
      }
    },
    threadId,
    host,
  );
}

describe('Transcript transition geometry', () => {
  for (const reading of [false, true]) {
    it(`settles opened long work smoothly while ${reading ? 'reading a reply' : 'following the bottom'}`, async () => {
      await $('.status-bar').waitForExist();
      const id = randomUUID();
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: {
          title: 'Long work transition',
          cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
        },
      });
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await $('.messages[data-history-loaded="true"]').waitForExist();
      await transition(id, { kind: 'status', status: 'running' });
      const tool = (index, state) => ({
        id: `tool-${index}`,
        threadId: id,
        kind: 'tool',
        state,
        text: '',
        tool: {
          name: 'bash',
          arguments: { command: `printf output-${index}` },
          output: 'A completed command.\n'.repeat(3),
        },
      });
      for (let index = 0; index < 8; index++) {
        await invoke(
          'plugin:event|emit',
          hostRows({ threadId: id, kind: 'item', item: tool(index, 'running') }),
        );
      }
      await transition(id, {
        kind: 'item',
        item: {
          id: 'answer',
          threadId: id,
          kind: 'assistant',
          state: 'complete',
          text: 'The work is complete.\n\n'.repeat(reading ? 80 : 1),
        },
      });
      for (let index = 0; index < 7; index++) {
        await invoke(
          'plugin:event|emit',
          hostRows({ threadId: id, kind: 'item', item: tool(index, 'complete') }),
        );
      }
      // The reader opens the running work; its last call then finishes under them.
      await openSpans();
      await $('.collapsed-updates .run-block').waitForExist();
      // Measure the call settling, not the spans opening: every span the reader
      // opened has drawn its content and ended its own opening motion.
      await browser.waitUntil(() =>
        browser.execute(() =>
          [...document.querySelectorAll('.collapsed-updates')].every(
            (span) =>
              span.querySelector(':scope > .work-content') && span.getAnimations().length === 0,
          ),
        ),
      );
      await browser.execute((reading) => {
        const viewport = document.querySelector('.messages');
        const answer = document.querySelector('.message.assistant');
        viewport.scrollTop = reading
          ? viewport.scrollTop +
            answer.getBoundingClientRect().top -
            viewport.getBoundingClientRect().top +
            100
          : viewport.scrollHeight;
        viewport.dispatchEvent(new Event('scroll'));
      }, reading);
      const result = await transition(id, { kind: 'item', item: tool(7, 'complete') });
      assert.equal(result.error, undefined);
      process.stdout.write(`Long work samples: ${JSON.stringify(result.samples)}\n`);
      // Every frame counts, the first after the change included.
      const steps = result.samples
        .slice(1)
        .map((sample, index) => Math.abs(sample.height - result.samples[index].height));
      assert.ok(Math.max(...steps) < 200, `Largest step: ${Math.max(...steps)}px`);
      if (!reading) {
        const below = result.samples.at(-1).below;
        assert.ok(below < 1, `The followed bottom fell ${below}px behind`);
      }
      if (reading) {
        const before = result.samples[0].answer;
        const drift = Math.max(...result.samples.map((sample) => Math.abs(sample.answer - before)));
        assert.ok(drift < 1, `Reading anchor drifted ${drift}px`);
      }
      await transition(id, { kind: 'status', status: 'idle' });
    });
  }
  it('keeps working, thinking, thought and worked on the same baseline', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'Transition geometry',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const put = (item) => transition(id, { kind: 'item', item: { threadId: id, ...item } });
    const at = new Date().toISOString();
    await put({
      id: 'prompt',
      kind: 'user',
      text: 'Check the transition geometry.',
      state: 'complete',
      at,
    });
    const working = await transition(id, { kind: 'status', status: 'running' });
    const thinking = await put({
      id: 'reasoning',
      kind: 'reasoning',
      state: 'running',
      text: '',
      at,
    });
    const thought = await put({
      id: 'reasoning',
      kind: 'reasoning',
      state: 'complete',
      text: 'A short reasoning summary.',
      at,
      doneAt: new Date(Date.parse(at) + 2000).toISOString(),
    });
    const worked = await put({
      id: 'answer',
      kind: 'assistant',
      state: 'complete',
      text: 'The result is ready.',
      at: new Date(Date.parse(at) + 3000).toISOString(),
    });
    const idle = await transition(id, { kind: 'status', status: 'idle' });
    for (const result of [working, thinking, thought, worked, idle])
      assert.equal(result.error, undefined);
    process.stdout.write(
      `Transition samples: ${JSON.stringify({ working, thinking, thought, worked, idle })}\n`,
    );
    const viewports = [working, thinking, thought, worked, idle].flatMap((phase) =>
      phase.samples.map((sample) => sample.viewport),
    );
    assert.ok(
      Math.max(...viewports) - Math.min(...viewports) < 1,
      'Activity timing must not resize the transcript',
    );
    assert.equal(thinking.samples.at(-1).height, thought.samples.at(-1).height);
    const answers = worked.samples
      .filter((sample) => sample.answer !== undefined)
      .map((sample) => sample.answer);
    assert.ok(
      Math.max(...answers) - Math.min(...answers) < 1,
      'Settling reasoning must not move the reply',
    );
    const baseline = working.samples.at(-1).line;
    for (const phase of [thinking, thought, worked, idle]) {
      assert.ok(
        Math.abs(phase.samples.at(-1).line - baseline) < 1,
        JSON.stringify({ baseline, final: phase.samples.at(-1) }),
      );
    }
  });
});
