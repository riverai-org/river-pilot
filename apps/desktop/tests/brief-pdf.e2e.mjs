import { Buffer } from 'node:buffer';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { solidPng } from './png.mjs';
import { setTheme, settleAnimations } from './theme.mjs';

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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

/** Keeps the bytes of each PDF the host makes, which the window hands to the save dialog. */
async function keepPdfs() {
  await browser.execute(() => {
    const original = window.fetch;
    const url = window.__TAURI_INTERNALS__.convertFileSrc('brief_pdf', 'ipc');
    window.__pdfs = [];
    window.fetch = async (input, options) => {
      const response = await original(input, options);
      if (input === url) window.__pdfs.push(new Uint8Array(await response.clone().arrayBuffer()));
      return response;
    };
  });
}

const savedNames = () =>
  browser.execute(() => (window.__riverPilotSaved ?? []).map(({ name }) => name));

/** The last PDF kept, once `count` files have been saved. */
async function savedPdf(count) {
  await browser
    .waitUntil(async () => (await savedNames()).length === count, { timeout: 30_000 })
    .catch(async () => {
      const log = await browser.execute(() => window.__riverPilotDebugLog ?? []);
      throw new Error(`there were never ${count} saved files: ${log.join('; ')}`);
    });
  const pdf = await browser.execute(() => {
    let binary = '';
    for (const byte of window.__pdfs.at(-1)) binary += String.fromCharCode(byte);
    return window.btoa(binary);
  });
  return Buffer.from(pdf, 'base64');
}

describe('Brief as a PDF', () => {
  it('downloads a brief with its local image from the toolbar menu, in dark mode, twice', async () => {
    const cwd = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'brief-pdf');
    await mkdir(cwd, { recursive: true });
    await writeFile(join(cwd, 'chart.png'), solidPng(800, 450, [43, 95, 168]));
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Sales research', model: 'gpt-5.5', cwd },
    });
    await $(`.thread-row[data-thread="${threadId}"]`).waitForExist({ timeout: 15_000 });
    await browser.waitUntil(
      async () =>
        !(await invoke('snapshot')).threads.find((thread) => thread.id === threadId)?.setup,
      { timeoutMsg: 'the thread never finished its workspace setup' },
    );
    await $(`.thread-row[data-thread="${threadId}"] .thread-select`).click();
    const brief = await invoke('workflow', {
      threadId,
      operation: 'create_brief',
      input: {
        title: 'Sales by region',
        summary: 'Where sales grew this quarter',
        text: 'Sales grew in **every region**.\n\n## By month\n\n![Sales by month](chart.png)\n\nSee [the source](https://example.com/sales).\n',
      },
    });
    await setTheme('dark');
    await invoke('workflow', {
      threadId,
      operation: 'ui',
      input: { action: 'open_document', document: `artifact:${brief.id}` },
    });
    const bar = $('.workspace-panel:not([hidden]) .brief-bar');
    await bar.waitForDisplayed();
    await keepPdfs();

    const download = bar.$('button[aria-label="Download"]');
    const menu = $('[role="menu"][aria-label="Download"]');
    await download.click();
    await menu.waitForDisplayed();
    await settleAnimations();
    await browser.saveScreenshot('test-results/brief-pdf-menu.png');
    await menu.$('[role="menuitem"]=Download as PDF').click();
    const first = await savedPdf(1);
    await writeFile('test-results/brief.pdf', first);
    assert.match((await savedNames())[0], /^\d{4}-\d{2}-\d{2}-sales-by-region\.pdf$/);
    assert.equal(first.subarray(0, 5).toString(), '%PDF-');
    // The picture is in the file: without it, two lines of text take far less.
    assert.match(first.toString('latin1'), /\/Subtype\s*\/Image/);
    assert.match(first.toString('latin1'), /\/URI\s*\(https:\/\/example\.com\/sales\)/);
    assert.ok(!first.includes(cwd), 'the PDF names a folder on this computer');

    // On Linux a second page once found no scheme to load from.
    await download.click();
    await menu.$('[role="menuitem"]=Download as PDF').click();
    const second = await savedPdf(2);
    assert.ok(Math.abs(second.length - first.length) < 200, `${first.length}, ${second.length}`);
  });
});
