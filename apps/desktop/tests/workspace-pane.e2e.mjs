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
  assert.equal(response.error, undefined, `invoke ${command}: ${response.error}`);
  return response.result;
}

async function create(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, model: 'gpt-5.5', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`.thread-row[data-thread="${id}"]`).waitForExist({ timeout: 15_000 });
  await browser.waitUntil(
    async () => !(await invoke('snapshot')).threads.find((thread) => thread.id === id)?.setup,
    { timeoutMsg: `${title} never finished its workspace setup` },
  );
  return id;
}

const plan = (threadId, name) =>
  invoke('workflow', {
    threadId,
    operation: 'create_plan',
    input: { name, overview: name, plan: `# ${name}`, todos: [] },
  });

const pane = () => browser.execute(() => document.querySelector('.app').dataset.right);

async function select(id, title) {
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === title, {
    timeoutMsg: `${title} never opened`,
  });
}

async function expectPane(state, why) {
  await browser.waitUntil(async () => (await pane()) === state, {
    timeoutMsg: `${why}: the workspace pane stayed ${await pane()}`,
  });
}

async function setPerThread(enabled) {
  await browser.executeAsync((done) =>
    window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done),
  );
  await $('.settings-window').waitForDisplayed();
  await $('.settings-nav').$('button=Appearance').click();
  const checkbox = $('input[aria-describedby="pane-per-thread-help"]');
  await checkbox.waitForDisplayed();
  if ((await checkbox.isSelected()) !== enabled) await checkbox.click();
  await $('.settings-footer').$('button=Done').click();
  await $('.settings-window').waitForExist({ reverse: true });
}

describe('Workspace pane', () => {
  it('shares the pane shown or hidden state across threads by default', async () => {
    await $('.status-bar').waitForExist();
    const one = await create('Shared one');
    const two = await create('Shared two');

    await select(one, 'Shared one');
    await expectPane('hidden', 'starts hidden with nothing open');
    await $('button[aria-label="Show right pane"]').click();
    await expectPane('shown', 'Show right pane');

    // Default mode keeps one sidebar state across every thread.
    await select(two, 'Shared two');
    await expectPane('shown', 'showing Shared one’s pane keeps it shown on Shared two');
    await $('button[aria-label="Hide right pane"]').click();
    await expectPane('hidden', 'Hide right pane');
    await select(one, 'Shared one');
    await expectPane('hidden', 'hiding Shared two’s pane keeps it hidden on Shared one');

    // The shared choice survives a restart of the window.
    await $('button[aria-label="Show right pane"]').click();
    await expectPane('shown', 'Show right pane before refresh');
    await browser.refresh();
    await $('.title-bar h1').waitForExist();
    await expectPane('shown', 'Shared one after a restart');
    await select(two, 'Shared two');
    await expectPane('shown', 'Shared two stays shown after a restart');
  });

  it('keeps the pane shown or hidden per thread when enabled in Settings and opens it for an agent’s document', async () => {
    await $('.status-bar').waitForExist();
    await setPerThread(true);
    const alpha = await create('Alpha');
    const beta = await create('Beta');

    await select(alpha, 'Alpha');
    await plan(alpha, 'First plan');
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    await expectPane('shown', 'a new plan shows its thread’s pane');
    await $('button[aria-label="Hide right pane"]').click();
    await expectPane('hidden', 'Hide right pane');

    // Beta keeps its own pane: hiding Alpha's did not hide it.
    await select(beta, 'Beta');
    await expectPane('hidden', 'Beta has nothing open in its pane');
    await $('button[aria-label="Show right pane"]').click();
    await expectPane('shown', 'Show right pane');
    await $('button[aria-label="Hide right pane"]').click();
    await expectPane('hidden', 'Hide right pane');

    // Alpha's open plan tab does not open the pane it hid.
    await select(alpha, 'Alpha');
    await expectPane('hidden', 'switching to a thread with tabs');
    await $('button[aria-label="Show right pane"]').click();
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    await select(beta, 'Beta');
    await expectPane('hidden', 'showing Alpha’s pane never shows Beta’s');
    // Returning from a thread with no open pane restores Alpha's open pane.
    await select(alpha, 'Alpha');
    await expectPane('shown', 'Alpha kept its pane shown after visiting Beta');
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();

    // A plan an agent opens while its thread is off screen comes in front in
    // that thread's pane without reopening a pane the user closed, even when
    // the currently visible thread has its own pane open.
    await $('button[aria-label="Hide right pane"]').click();
    await expectPane('hidden', 'Hide right pane');
    await select(beta, 'Beta');
    await $('button[aria-label="Show right pane"]').click();
    await expectPane('shown', 'Show Beta’s right pane');
    const second = await plan(alpha, 'Second plan');
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === alpha)?.document ===
        `artifact:${second.id}`,
    );
    assert.equal(await pane(), 'shown', 'an off-screen thread’s plan leaves Beta’s pane alone');
    await select(alpha, 'Alpha');
    const front = () =>
      browser.execute(
        () => document.querySelector('.document-pane .editor-tab.active [role="tab"]')?.textContent,
      );
    await browser.waitUntil(async () => (await front()) === 'Second plan', {
      timeoutMsg: 'the agent’s plan never came in front in its thread’s pane',
    });
    assert.equal(await pane(), 'hidden', 'an off-screen plan never reopens a thread’s closed pane');
    await $('button[aria-label="Show right pane"]').click();
    await expectPane('shown', 'Show right pane');
    await browser.waitUntil(
      async () =>
        (await $('.workspace-panel:not([hidden]) .plan-preview').isDisplayed()) &&
        (await $('.editor-tab.active [role="tab"]').getText()) === 'Second plan',
      { timeoutMsg: 'the agent’s plan never showed in its thread’s pane' },
    );

    // Hide Beta so the restart check confirms each thread's independent saved state.
    await select(beta, 'Beta');
    await $('button[aria-label="Hide right pane"]').click();
    await expectPane('hidden', 'Hide Beta’s right pane');
    await select(alpha, 'Alpha');
    await expectPane('shown', 'Alpha stays open after hiding Beta');

    // Each thread's choice survives a restart of the window.
    await browser.refresh();
    await $('.title-bar h1').waitForExist();
    await expectPane('shown', 'Alpha after a restart');
    await select(beta, 'Beta');
    await expectPane('hidden', 'Beta after a restart');
    await select(alpha, 'Alpha');
    await expectPane('shown', 'Alpha reopens after visiting Beta after a restart');
  });

  it('toggles right-panel tabs with Cmd/Ctrl+1..9 by default (switch, collapse, reopen)', async () => {
    await $('.status-bar').waitForExist();
    const threadId = await create('Tab hotkeys');
    await select(threadId, 'Tab hotkeys');

    await plan(threadId, 'Alpha plan');
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    await expectPane('shown', 'first plan opens right panel');

    await plan(threadId, 'Beta plan');
    await browser.waitUntil(
      async () =>
        (await browser.execute(
          () =>
            document.querySelector('.document-pane .editor-tab.active [role="tab"]')?.textContent,
        )) === 'Beta plan',
      { timeoutMsg: 'second plan never became active tab' },
    );

    const pressTabShortcut = (n) =>
      browser.execute((digit) => {
        const mac = navigator.platform.toLowerCase().includes('mac');
        window.dispatchEvent(
          new window.KeyboardEvent('keydown', {
            key: String(digit),
            code: `Digit${digit}`,
            metaKey: mac,
            ctrlKey: !mac,
            bubbles: true,
            cancelable: true,
          }),
        );
      }, n);

    const activeTabTitle = () =>
      browser.execute(
        () => document.querySelector('.document-pane .editor-tab.active [role="tab"]')?.textContent,
      );

    // Cmd/Ctrl+1 switches from Beta plan (tab 2) to Alpha plan (tab 1).
    await pressTabShortcut(1);
    await browser.waitUntil(async () => (await activeTabTitle()) === 'Alpha plan', {
      timeoutMsg: 'Cmd/Ctrl+1 never switched to tab 1',
    });
    assert.equal(await pane(), 'shown', 'switching tabs keeps the right panel open');

    // Pressing Cmd/Ctrl+1 again while tab 1 is active collapses the right panel.
    await pressTabShortcut(1);
    await expectPane('hidden', 'pressing active tab shortcut collapses right panel');

    // Pressing Cmd/Ctrl+2 while collapsed reopens the right panel directly on tab 2.
    await pressTabShortcut(2);
    await expectPane('shown', 'pressing tab 2 shortcut reopens right panel');
    await browser.waitUntil(async () => (await activeTabTitle()) === 'Beta plan', {
      timeoutMsg: 'Cmd/Ctrl+2 never switched to tab 2 on reopen',
    });
  });
});
