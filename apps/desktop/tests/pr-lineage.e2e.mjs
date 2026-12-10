import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, rename, writeFile } from 'node:fs/promises';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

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

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const act = (action) => invoke('act', { action });
const prs = async (id) => (await workflow(id, 'details', { view: 'full' })).prs;

async function send(id, prompt) {
  await act({
    action: 'send',
    id,
    request: randomUUID(),
    prompt,
    skills: [],
    attachments: [],
    delivery: 'queue',
  });
}

async function replaceForge(forge) {
  const path = process.env.RIVER_PILOT_TEST_FORGE;
  const temporary = `${path}.${randomUUID()}.tmp`;
  await writeFile(temporary, JSON.stringify(forge));
  await rename(temporary, path);
}

describe('PR ownership in a thread lineage', () => {
  it("lists a child's PR on the parent with its provenance, through retirement, merge digests, and detach", async () => {
    await $('.status-bar').waitForExist();
    const parent = randomUUID();
    const watcher = randomUUID();
    for (const [id, title] of [
      [parent, 'PR parent'],
      [watcher, 'Staff watcher'],
    ])
      await workflow(id, 'create', { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
    await send(watcher, `watch fixture ${parent}`);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, watcher)).some(
        (item) => item.kind === 'assistant' && item.text === 'Watching.',
      ),
    );

    const url = 'https://github.com/river-pilot/repo/pull/61';
    const forge = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    forge[url] = {
      ...forge['https://github.com/river-pilot/repo/pull/41'],
      id: 'PR_61',
      url,
      number: 61,
      title: 'Child change',
      state: 'OPEN',
      mergedAt: null,
    };
    await replaceForge(forge);

    const group = await workflow(parent, 'warp', { op: 'create', name: 'Lineage' });
    await workflow(parent, 'warp', { op: 'assign', warp: group.id });
    const child = await workflow(parent, 'warp', {
      op: 'spawn',
      title: 'PR child',
      prompt: `attach pr fixture ${url}`,
    });
    assert.equal(child.parent, parent);
    await browser.waitUntil(async () =>
      (await readTranscript(invoke, child.id)).some(
        (item) => item.kind === 'assistant' && item.text.startsWith('Attached:'),
      ),
    );
    const attached = (await readTranscript(invoke, child.id)).find(
      (item) => item.tool?.name === 'attach_pr',
    );
    const record = JSON.parse(attached.tool.output);
    assert.equal(record.threadId, parent);
    assert.equal(record.via, child.id);
    assert.deepEqual(
      (await prs(parent)).map((pr) => [pr.url, pr.via]),
      [[url, child.id]],
    );
    assert.deepEqual(await prs(child.id), []);
    for (const caller of [parent, child.id]) {
      const status = await workflow(caller, 'pr_status');
      assert.equal(status.pr.url, url);
    }

    await $(`[data-thread="${parent}"] .thread-pr-more`).waitForDisplayed();
    await $(`[data-thread="${parent}"] .thread-select`).click();
    await $(`[data-thread="${parent}"].selected`).waitForDisplayed();
    // The sidebar's Pull requests page lists it.
    await $('.destinations [data-destination="prs"]').click();
    const row = $('.prs-row*=#61');
    await row.waitForDisplayed();
    assert.ok((await row.getText()).includes('Child change'));

    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === child.id).delegation ===
        'result_ready',
    );
    await workflow(parent, 'warp', { op: 'finish', thread: child.id });
    assert.equal(
      (await invoke('snapshot')).threads.find((t) => t.id === child.id).placement,
      'retired',
    );
    await row.waitForDisplayed();
    assert.deepEqual(
      (await prs(parent)).map((pr) => pr.url),
      [url],
    );

    forge[url].state = 'MERGED';
    forge[url].mergedAt = new Date().toISOString();
    await replaceForge(forge);
    // The forge changed externally within pr_poller's 5 s retained cache window;
    // watch_pr polls the forge directly, updates the retained cache, and records the merge.
    const watched = await workflow(child.id, 'watch_pr', { until: ['closed'] });
    assert.equal(watched.pr.state, 'MERGED');
    const merged = await workflow(child.id, 'pr_status', { url });
    assert.equal(merged.pr.state, 'MERGED');
    const mergeDigest = async () =>
      (await readTranscript(invoke, watcher)).find(
        (item) => item.kind === 'peer' && item.text.includes('PR #61 merged'),
      );
    await browser.waitUntil(async () => (await mergeDigest()) !== undefined);
    const digest = await mergeDigest();
    assert.equal(digest.from, parent);
    assert.ok(digest.text.includes('"PR parent"'), digest.text);
    assert.equal((await prs(parent))[0].state, 'MERGED');

    assert.equal((await workflow(child.id, 'detach_pr', { url })).detached, true);
    assert.deepEqual(await prs(parent), []);
    await $('.prs-row*=#61').waitForExist({ reverse: true });
  });
});
