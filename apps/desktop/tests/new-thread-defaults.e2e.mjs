import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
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
  assert.equal(response.error, undefined);
  return response.result;
}

const act = (action) => invoke('act', { action });

describe('New thread model defaults', () => {
  it('waits for the first provider count instead of showing an estimated full context', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Initial context usage', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await $('.context-anchor').waitForExist();
    const ring = $('[aria-label="Context used"]');
    let seq = 1e12;
    const event = async (payload) => {
      seq += 1;
      await invoke('plugin:event|emit', {
        event: 'river-pilot-rows',
        payload: {
          entries: [
            {
              seq,
              tbl: 'events',
              key: String(seq),
              thread: id,
              row: { body: { threadId: id, ...payload } },
            },
          ],
          through: seq,
        },
      });
      await browser.executeAsync((done) =>
        window.requestAnimationFrame(() => window.requestAnimationFrame(done)),
      );
    };
    const usage = (used, estimated) =>
      event({ kind: 'usage', used, estimated, window: 272000, trigger: 197600 });
    assert.equal(await ring.isExisting(), false);
    await usage(300000, true);
    assert.equal(await ring.isExisting(), false);
    await usage(27200, false);
    await ring.waitForExist();
    assert.match(await ring.getAttribute('title'), /^10%/);
    await usage(300000, true);
    assert.match(await ring.getAttribute('title'), /^10%/);
    await event({ kind: 'compaction' });
    assert.equal(await ring.isExisting(), false);
    await usage(300000, true);
    assert.equal(await ring.isExisting(), false);
    await usage(13600, false);
    await ring.waitForExist();
    assert.match(await ring.getAttribute('title'), /^5%/);
  });

  it('creates with a context tier and changes it through the thread menu without changing model', async () => {
    await $('.status-bar').waitForExist();
    const { config } = await invoke('snapshot');
    const source = randomUUID();
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    await act({ action: 'set_config', patch: { defaultModel: 'gpt-5.5' } });
    try {
      await invoke('workflow', {
        threadId: source,
        operation: 'create',
        input: { title: 'Context tier source', cwd: workspace, model: 'gpt-5.5' },
      });
      await $(`.thread-row[data-thread="${source}"] .thread-select`).click();
      await $('[aria-label="New thread with options"]').click();
      await $('[aria-label="Thread name"]').setValue('Explicit context tier');
      await $('[aria-label="Project"]').setValue(workspace);
      await browser.waitUntil(async () =>
        browser.execute(
          (workspace) =>
            [...document.querySelector('[aria-label="Workspace"]').options].some(
              (option) => option.value === workspace,
            ),
          workspace,
        ),
      );
      await browser.execute((workspace) => {
        for (const [label, value] of [
          ['Workspace', workspace],
          ['Context window', '1000000'],
        ]) {
          const select = document.querySelector(`.new-thread-form [aria-label="${label}"]`);
          select.value = value;
          select.dispatchEvent(new Event('change', { bubbles: true }));
        }
      }, workspace);
      const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
      await $('.new-thread-form').$('button=Create thread').waitForEnabled();
      await $('.new-thread-form').$('button=Create thread').click();
      let created;
      await browser.waitUntil(async () => {
        const snapshot = await invoke('snapshot');
        created = snapshot.threads.find((thread) => !before.has(thread.id));
        return created && snapshot.view.selected === created.id;
      });
      assert.equal(created.contextWindow, 1_000_000);
      // A model id is created as the reference of the first provider that
      // lists it: the fixture lists gpt-5.5 on OpenAI first.
      assert.equal(created.model, 'openai/gpt-5.5');
      await browser.waitUntil(async () =>
        (await $('[aria-label="Model"]').getAttribute('title')).includes('1M'),
      );
      await browser.execute((id) => {
        const row = document.querySelector(`.thread-row[data-thread="${id}"]`);
        const rect = row.getBoundingClientRect();
        row.dispatchEvent(
          new MouseEvent('contextmenu', {
            bubbles: true,
            clientX: rect.x + 20,
            clientY: rect.y + 10,
          }),
        );
      }, created.id);
      await $('.context-menu [aria-haspopup="menu"]').click();
      await $('.context-window-options [role="menuitemradio"]').click();
      await browser.waitUntil(async () => {
        const updated = (await invoke('snapshot')).threads.find(
          (thread) => thread.id === created.id,
        );
        return updated.contextWindow === null;
      });
      assert.equal(
        (await invoke('snapshot')).threads.find((thread) => thread.id === created.id).model,
        'openai/gpt-5.5',
      );
      await browser.waitUntil(async () =>
        (await $('[aria-label="Model"]').getAttribute('title')).includes('400K'),
      );
    } finally {
      await act({ action: 'set_config', patch: { defaultModel: config.defaultModel } });
    }
  });

  it('uses configured defaults instead of the last used thread for quick, warp, and dialog creation', async () => {
    await $('.status-bar').waitForExist();
    const { config } = await invoke('snapshot');
    const source = randomUUID();
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    await invoke('workflow', {
      threadId: source,
      operation: 'create',
      input: {
        title: 'Custom model source',
        cwd: workspace,
        model: 'claude-opus-5',
        effort: 'xhigh',
        contextWindow: 1_000_000,
      },
    });
    await act({ action: 'create_warp', name: 'Default model test', threads: [source] });
    await act({ action: 'set_config', patch: { defaultModel: 'gpt-5.5', defaultEffort: 'low' } });
    // The fixture writes directly to the host. Load its config before creating a thread.
    await browser.refresh();
    await $('.status-bar').waitForExist();
    const selectSource = async () => {
      await $(`.thread-row[data-thread="${source}"] .thread-select`).click();
      await browser.waitUntil(async () =>
        (await $('[aria-label="Model"]').getText()).includes('Claude Opus 5'),
      );
    };
    try {
      for (const mode of ['quick', 'warp', 'dialog']) {
        await selectSource();
        const before = new Set((await invoke('snapshot')).threads.map((thread) => thread.id));
        if (mode === 'quick') {
          await $('[aria-label="New thread"]').click();
        } else if (mode === 'warp') {
          await $('[aria-label="New thread in Default model test"]').click();
        } else {
          await $('[aria-label="New thread with options"]').click();
          await $('[aria-label="Thread name"]').setValue('Default model from dialog');
          await $('[aria-label="Project"]').setValue(workspace);
          await browser.waitUntil(async () =>
            browser.execute(
              (workspace) =>
                !!document.querySelector(
                  `select[aria-label="Workspace"] option[value="${window.CSS.escape(workspace)}"]`,
                ),
              workspace,
            ),
          );
          await browser.execute((workspace) => {
            const select = document.querySelector('[aria-label="Workspace"]');
            select.value = workspace;
            select.dispatchEvent(new Event('change', { bubbles: true }));
          }, workspace);
          await $('.new-thread-form').$('button=Create thread').waitForEnabled();
          await $('.new-thread-form').$('button=Create thread').click();
        }
        let created;
        await browser.waitUntil(async () => {
          const snapshot = await invoke('snapshot');
          created = snapshot.threads.find((thread) => !before.has(thread.id));
          return !!created && snapshot.view.selected === created.id;
        });
        assert.equal(created.model, 'openai/gpt-5.5', mode);
        assert.equal(created.effort, 'low', mode);
        assert.equal(created.window, 0, mode);
        assert.equal(created.contextWindow, null, mode);
        assert.equal(created.cwd, workspace, mode);
      }
      const original = (await invoke('snapshot')).threads.find((thread) => thread.id === source);
      assert.equal(original.model, 'claude-opus-5');
      assert.equal(original.effort, 'xhigh');
      assert.equal(original.contextWindow, 1_000_000);
    } finally {
      await act({
        action: 'set_config',
        patch: { defaultModel: config.defaultModel, defaultEffort: config.defaultEffort },
      });
    }
  });
});
