import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { openSpans, readTranscript } from './transcript.mjs';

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

// One call whose output names its thread, then the reply.
const SCRIPT = `scripted fixture ${JSON.stringify([
  { call: { name: 'read_thread', arguments: {} } },
  { final: 'Read the thread.' },
])}`;

const hosts = () => invoke('backend', { method: 'hosts', params: {} });
const select = async (id) => {
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  await $(`.thread-row[data-thread="${id}"].selected`).waitForDisplayed();
};
/** The text of the output a tool call's expanded line shows, or `null` while it shows none. */
const shownOutput = (id) =>
  browser.execute((id) => {
    const field = [...document.querySelectorAll(`.tool-line[data-call-id="${id}"] .trace-field`)]
      .filter((field) => field.querySelector(':scope > span')?.textContent === 'output')
      .at(0);
    return field?.querySelector('pre')?.textContent ?? null;
  }, id);

describe('A finished tool call read back from history', () => {
  const local = randomUUID();
  const remote = randomUUID();

  it('shows its output when expanded, on this computer and on a linked one', async () => {
    await browser.waitUntil(async () => (await hosts()).hosts[0]?.synced === true, {
      timeout: 30_000,
      timeoutMsg: 'the hub never synced the peer',
    });
    for (const [id, input] of [
      [local, { title: 'Here', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE }],
      [remote, { title: 'On the peer', host: 'peer' }],
    ]) {
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { ...input, model: 'gpt-5.5' },
      });
      await select(id);
      await $('[aria-label="Message"]').setValue(SCRIPT);
      await $('[aria-label="Send"]').click();
      await browser.waitUntil(
        async () =>
          (await readTranscript(invoke, id)).some(
            (item) => item.kind === 'assistant' && item.text === 'Read the thread.',
          ),
        { timeout: 30_000, timeoutMsg: `the turn on ${input.title} never finished` },
      );
    }
    // A reloaded window reads its transcripts from pages that leave out a finished call's output.
    await browser.refresh();
    for (const id of [local, remote]) {
      const call = (await readTranscript(invoke, id)).find(
        (item) => item.tool?.name === 'read_thread',
      );
      assert.equal(JSON.parse(call.tool.output).thread.id, id);
      const page = await invoke('transcript_page', { threadId: id });
      const header = page.items.find((item) => item.id === call.id);
      assert.equal(header.tool.output, undefined, 'the window’s page carries the output');
      assert.equal(header.tool.outputBytes, Buffer.byteLength(call.tool.output));

      await select(id);
      const line = $(`.tool-line[data-call-id="${call.id}"]`);
      await browser.waitUntil(async () => (await openSpans(), line.isExisting()), {
        timeoutMsg: 'the read_thread call is not in the opened work',
      });
      assert.equal(await shownOutput(call.id), null, 'the output showed before it was asked for');
      await line.$('summary').click();
      await browser.waitUntil(async () => (await shownOutput(call.id)) === call.tool.output, {
        timeoutMsg: 'the expanded call never showed its output',
      });
    }
  });
});
