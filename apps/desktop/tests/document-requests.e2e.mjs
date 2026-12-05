import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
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
  assert.equal(response.error, undefined);
  return response.value;
}

const workflow = (threadId, operation, input = {}) =>
  invoke('workflow', { threadId, operation, input });
const openDocument = (id, document) => workflow(id, 'ui', { action: 'open_document', document });
async function select(id) {
  const row = $(`[data-thread="${id}"] .thread-select`);
  await row.waitForDisplayed();
  await row.click();
  await $(`[data-thread="${id}"].selected`).waitForDisplayed();
}

async function handled(id, document) {
  await browser.waitUntil(async () =>
    browser.execute(
      (id, document) => {
        const saved = JSON.parse(window.localStorage.getItem(`river-pilot-workspace-${id}`) ?? '{}');
        return saved.document === document;
      },
      id,
      document,
    ),
  );
}

async function create(title) {
  const id = randomUUID();
  await workflow(id, 'create', { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE });
  return id;
}

const noBanner = async () =>
  assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);

describe('Document requests', () => {
  it('routes saved and explicit built-in views without treating their IDs as file paths', async () => {
    const origin = await create('Saved PR view');
    const other = await create('Other thread');
    // A thread's PRs are the sidebar's Pull requests page, never a file.
    await openDocument(origin, 'prs');
    // Opening the thread opens the page it asked for, in its place.
    await $(`[data-thread="${origin}"] .thread-select`).click();
    await $('.destination-page[data-destination="prs"]').waitForDisplayed();
    await handled(origin, 'prs');
    await noBanner();
    await select(other);
    await noBanner();
    await select(origin);
    await noBanner();
    for (const [document, title] of [
      ['plans', 'Plans'],
      ['work', 'Work Log'],
    ]) {
      await openDocument(origin, document);
      await browser.waitUntil(async () =>
        (await $('[role="tab"][aria-selected="true"]').getText()).includes(title),
      );
      await handled(origin, document);
      await noBanner();
    }
    await openDocument(origin, 'prs');
    await $('.destination-page[data-destination="prs"]').waitForDisplayed();
    await handled(origin, 'prs');
    await noBanner();
  });

  it("sends the agent's document errors to the agent without showing the user, and allows an explicit retry", async () => {
    const origin = await create('Missing file');
    const other = await create('Unrelated work');
    const filename = `missing-${randomUUID()}.md`;
    await select(origin);
    await openDocument(origin, filename);
    await handled(origin, filename);
    // River Pilot's report to the agent folds into a span; open each span to read it.
    await browser.waitUntil(async () => {
      for (const summary of await $$('.collapsed-updates:not([open]) > summary'))
        await summary.click();
      return (await $$('.peer-row .message-from').map((from) => from.getText())).some((text) =>
        text.includes('River Pilot'),
      );
    });
    await noBanner();
    for (let visit = 0; visit < 3; visit++) {
      await select(other);
      await noBanner();
      await select(origin);
      await invoke('act', {
        action: { action: 'set_title', id: origin, title: `Missing file ${visit}` },
      });
      await noBanner();
    }
    await browser.refresh();
    await $(`[data-thread="${origin}"].selected`).waitForDisplayed();
    await noBanner();
    await openDocument(origin, filename);
    await noBanner();
    await writeFile(join(process.env.RIVER_PILOT_TEST_WORKSPACE, filename), '# Recovered document\n');
    await openDocument(origin, filename);
    await $('.workspace-panel:not([hidden]) .file-preview h1').waitForDisplayed();
    await noBanner();
    await select(other);
    await noBanner();
  });
});
