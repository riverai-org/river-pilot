import { openDecision } from './question-panel.mjs';
import { tabAction, renameEditor, saveEditor, editorKey } from './editor-actions.mjs';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readFile, rename, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $, $$ } from '@wdio/globals';
import { after, before, describe, it } from 'mocha';
import { openSpans, readTranscript } from './transcript.mjs';
import { resizeWindow } from './pane-width.mjs';
import { openView } from './workspace-views.mjs';

const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
const worktreeRoot = dirname(workspace);
const threadButton = (title) => $(`button.thread-select*=${title}`);
const message = () => $('[aria-label="Message"]');

async function threadStatus(title) {
  return browser.execute(
    (button) => {
      const tooltip = document.getElementById(button.getAttribute('aria-describedby'));
      return tooltip.querySelector('.thread-tooltip-status').textContent;
    },
    await threadButton(title),
  );
}

async function killFromShortcut(title) {
  await browser.keys(['Meta', '\\']);
  await $('dialog.kill-dialog').waitForDisplayed();
  await $('dialog.kill-dialog').$('button=Kill thread').click();
  await browser.waitUntil(async () => !/running|waiting/i.test(await threadStatus(title)), {
    timeoutMsg: `Kill thread left ${title} ${await threadStatus(title)}`,
  });
}

async function withThreadActions(title, action) {
  await threadButton(title).waitForDisplayed();
  await browser.execute((title) => {
    const row = [...document.querySelectorAll('.thread-row')].find(
      (row) => row.querySelector('.thread-label strong')?.textContent === title,
    );
    const rule = [...document.styleSheets]
      .flatMap((sheet) => [...sheet.cssRules])
      .find((rule) => rule.selectorText?.includes('.thread-row:focus-within .thread-actions'));
    // Background WebViews skip :focus-within and CSP blocks <style>, so emulate via CSSOM.
    const sheet = rule.parentStyleSheet;
    sheet.insertRule(
      rule.cssText.replaceAll(':focus-within', '.test-thread-focus'),
      sheet.cssRules.length,
    );
    row.classList.add('test-thread-focus');
    row.querySelector('.thread-select').focus();
  }, title);
  try {
    return await action();
  } catch (error) {
    const shown = await browser.execute((title) => {
      const row = [...document.querySelectorAll('.thread-row')].find(
        (row) => row.querySelector('.thread-label strong')?.textContent === title,
      );
      return {
        queued: window.localStorage.getItem('river-pilot-pending-intents:hub'),
        section: row?.closest('section, [role="group"]')?.getAttribute('aria-label') ?? null,
        actions: [...(row?.querySelectorAll('.thread-actions button') ?? [])].map((button) =>
          button.getAttribute('aria-label'),
        ),
      };
    }, title);
    const held = (await invoke('snapshot')).threads.find((thread) => thread.title === title);
    throw new Error(
      `${error.message}; the window shows ${title} ${JSON.stringify(shown)}, the host has placement ${held?.placement}`,
      { cause: error },
    );
  } finally {
    await browser.execute(() => {
      for (const sheet of document.styleSheets)
        for (let index = sheet.cssRules.length - 1; index >= 0; index--)
          if (sheet.cssRules[index].cssText.includes('.test-thread-focus')) sheet.deleteRule(index);
      for (const row of document.querySelectorAll('.test-thread-focus'))
        row.classList.remove('test-thread-focus');
    });
  }
}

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

async function localDraft(id) {
  const { drafts } = await invoke('compose_load');
  return drafts.find((draft) => draft.threadId === id)?.text;
}

async function menuEvent(name) {
  const error = await browser.executeAsync((name, done) => {
    window.__TAURI__.event.emit(name).then(
      () => done(null),
      (error) => done(String(error)),
    );
  }, name);
  assert.equal(error, null);
}

async function writeForge(forge) {
  const file = process.env.RIVER_PILOT_TEST_FORGE;
  await writeFile(`${file}.tmp`, JSON.stringify(forge));
  await rename(`${file}.tmp`, file);
}

async function reloadApp() {
  await browser.refresh();
  await message().waitForDisplayed({ timeoutMsg: 'the composer did not show after the reload' });
}

/** Shows the open document as `view`, 'Preview' or 'Editor', with its one view toggle. */
async function documentView(view) {
  const toggle = $('button.document-view-toggle');
  await toggle.waitForExist();
  if ((await toggle.getText()) !== view) return;
  await toggle.click();
  await browser.waitUntil(async () => (await toggle.getText()) !== view);
}

async function tabActionEnabled(label) {
  await contextMenu('.editor-tab.active');
  const item = $('.editor-tab-menu').$(`button=${label}`);
  await item.waitForExist();
  const enabled = await item.isEnabled();
  await $('.editor-tab.active [role="tab"]').click();
  await $('.editor-tab-menu').waitForExist({ reverse: true });
  return enabled;
}

async function contextMenu(selector) {
  // The embedded driver does not deliver secondary clicks as contextmenu events.
  await $(selector).waitForExist();
  await browser.execute((selector) => {
    const element = document.querySelector(selector);
    const rect = element.getBoundingClientRect();
    element.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.left + 4,
        clientY: rect.top + 4,
      }),
    );
  }, selector);
}

async function threadContextMenu(title) {
  await threadButton(title).waitForExist();
  await browser.execute((title) => {
    const row = [...document.querySelectorAll('.thread-row')].find((r) =>
      r.textContent.includes(title),
    );
    const rect = row.getBoundingClientRect();
    row.dispatchEvent(
      new MouseEvent('contextmenu', {
        bubbles: true,
        clientX: rect.left + 20,
        clientY: rect.top + 10,
      }),
    );
  }, title);
}

async function choose(label, value) {
  // The embedded driver does not apply native option selection on click.
  await $(`[aria-label="${label}"]`).waitForExist();
  await browser.execute(
    (label, value) => {
      const element = document.querySelector(`[aria-label="${label}"]`);
      element.value = value;
      element.dispatchEvent(new Event('change', { bubbles: true }));
    },
    label,
    value,
  );
  await browser.waitUntil(async () => (await $(`[aria-label="${label}"]`).getValue()) === value);
}

async function openDialog(title) {
  await contextMenu('button.new-thread');
  await $('[aria-label="Thread name"]').setValue(title);
  await $('[aria-label="Project"]').setValue(workspace);
  await $('[aria-label="Workspace"]').waitForExist();
}

async function create(title) {
  await openDialog(title);
  await $(`[aria-label="Workspace"] option[value="${workspace}"]`).waitForExist();
  await choose('Workspace', workspace);
  await $('button=Create thread').click();
  await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === title);
}

async function send(text) {
  await message().setValue(text);
  const button = await $('button[aria-label="Send"]');
  await button.waitForEnabled({
    timeoutMsg: 'Send stayed disabled: the thread history never loaded',
  });
  const count = (await $$('.message.user')).length;
  await button.click();
  await browser.waitUntil(
    async () => (await message().getValue()) === '' && (await $$('.message.user')).length > count,
    { interval: 20, timeoutMsg: 'Sent message did not appear in the transcript' },
  );
}

async function completedReplies(count, options = {}) {
  await browser.waitUntil(
    () =>
      browser.execute((count) => {
        const replies = [...document.querySelectorAll('.message.assistant')];
        return (
          replies.length === count &&
          replies.every((reply) => reply.querySelector('[aria-label="Fork from this message"]'))
        );
      }, count),
    { timeoutMsg: `Expected ${count} completed assistant replies`, ...options },
  );
}

/** Opens every span of folded work and waits until each shows its content. */
async function expandWorked() {
  await openSpans();
  await browser.waitUntil(() =>
    browser.execute(
      () =>
        document.querySelectorAll('.collapsed-updates[open] > .work-content').length ===
        document.querySelectorAll('.collapsed-updates[open]').length,
    ),
  );
}

async function recordMenu(item) {
  const toggle = await $('[aria-label="Workspace menu"]');
  if ((await toggle.getAttribute('aria-expanded')) !== 'true') await toggle.click();
  await $('.pane-menu').$(`button=${item}`).click();
}

async function dragThread(from, to, position) {
  await $('.sidebar-preview').waitForExist({ reverse: true });
  await browser.execute(
    (from, to, position) => {
      const row = (title) =>
        [...document.querySelectorAll('.thread-row')].find(
          (r) => r.querySelector('.thread-label strong')?.textContent === title,
        );
      const source = row(from);
      const target = row(to);
      const start = source.getBoundingClientRect();
      const end = (
        position === 'header' ? target.closest('.warp').querySelector('.warp-header') : target
      ).getBoundingClientRect();
      const startY = start.top + start.height / 2;
      const endY =
        position === 'header'
          ? end.top + end.height / 2
          : position === 'after'
            ? end.bottom - 4
            : end.top + 4;
      const pointer = (type, y, node) =>
        node.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            button: 0,
            clientX: start.left + 20,
            clientY: y,
            pointerId: 1,
          }),
        );
      pointer('pointerdown', startY, source.querySelector('.thread-select'));
      const steps = 6;
      for (let step = 1; step <= steps; step++)
        pointer('pointermove', startY + ((endY - startY) * step) / steps, window);
      pointer('pointerup', endY, window);
    },
    from,
    to,
    position,
  );
  await $('.sidebar-preview').waitForExist({ reverse: true });
}

async function steer(text) {
  await message().setValue(text);
  await pressEnter();
}

async function pressEnter() {
  await browser.execute(() => {
    document
      .querySelector('textarea[aria-label="Message"]')
      .dispatchEvent(
        new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
  });
}

describe('River Pilot desktop', () => {
  before(async () => {
    // The first-run wizard hides the sidebar until setup is complete.
    await invoke('backend', { method: 'dismiss_welcome', params: {} });
    await browser.refresh();
  });

  it('keeps five independent threads, drafts, and concurrent activity separate', async () => {
    await $('button.new-thread').waitForDisplayed();
    for (let index = 0; index < 5; index++) await create(`Thread ${index + 1}`);
    assert.equal((await $$('button.thread-select')).length, 5);
    const indicator = async () => {
      const control = await threadButton('Thread 1');
      await browser.waitUntil(
        () =>
          browser.execute(
            (thread) =>
              thread
                .getAnimations({ subtree: true })
                .filter(
                  (animation) => animation.effect?.getComputedTiming().iterations !== Infinity,
                ).length === 0,
            control,
          ),
        { timeout: 5000, timeoutMsg: 'Thread indicator transition did not settle' },
      );
      return browser.execute((thread) => {
        const icon = thread.querySelector('.thread-indicator');
        const box = icon.getBoundingClientRect();
        const orbit = icon.matches('.running') ? icon : null;
        const visibleShapes = (selector) =>
          [...icon.querySelectorAll(selector)].filter((shape) => {
            const style = window.getComputedStyle(shape);
            const opacity = window.getComputedStyle(
              shape.closest('[data-visible]') ?? shape,
            ).opacity;
            return Number(opacity) > 0 && (style.fill !== 'none' || style.stroke !== 'none');
          }).length;
        return {
          label: icon.getAttribute('aria-label'),
          circles: visibleShapes('circle'),
          paths: visibleShapes('path'),
          color: window.getComputedStyle(icon).color,
          animation: orbit ? window.getComputedStyle(orbit).animationName : 'none',
          geometry: [
            box.x,
            box.y,
            box.width,
            box.height,
            thread.querySelector('.thread-label').getBoundingClientRect().x,
          ],
        };
      }, control);
    };
    const idle = await indicator();
    assert.equal(idle.label, 'Idle');
    assert.equal(idle.circles, 1);
    assert.equal(idle.paths, 0);
    assert.equal(idle.animation, 'none');
    assert.deepEqual(idle.geometry.slice(2, 4), [16, 16]);
    assert.equal((await $$('.thread-select .thread-indicator')).length, 5);
    assert.equal((await $$('.thread-select .rank, .thread-select .status-dot')).length, 0);
    await threadButton('Thread 1').click();
    await send('slow thread');
    // The reader opens the live span to watch the reasoning.
    await browser.waitUntil(async () => {
      await openSpans();
      return $('.reasoning-trace').isDisplayed();
    });
    const thinking = await $('.reasoning-trace');
    const working = await indicator();
    assert.equal(working.label, 'Working');
    assert.equal(working.animation, 'none');
    const arc = $('.thread-select .thread-spinner-arc');
    assert.equal(await arc.getAttribute('data-spinning'), 'true');
    assert.equal(await arc.getAttribute('stroke-dashoffset'), null);
    const arcMotion = await browser.execute(
      (el) => {
        const style = window.getComputedStyle(el);
        return {
          tagName: el.tagName.toLowerCase(),
          animationName: style.animationName,
          animationPlayState: style.animationPlayState,
          transform: style.transform,
        };
      },
      await arc,
    );
    assert.equal(arcMotion.tagName, 'svg');
    assert.equal(arcMotion.animationName, 'spinner-turn');
    assert.equal(arcMotion.animationPlayState, 'running');
    await browser.waitUntil(async () => {
      const next = await browser.execute((el) => window.getComputedStyle(el).transform, await arc);
      return next !== arcMotion.transform;
    });
    assert.deepEqual(working.geometry, idle.geometry);
    assert.equal(await thinking.getAttribute('open'), null, 'active reasoning starts collapsed');
    assert.ok(!(await thinking.$('.reasoning-text').isExisting()));
    await thinking.$('summary').click();
    assert.match(await thinking.$('.reasoning-text').getText(), /Checking what the user asked/);
    await browser.saveScreenshot('test-results/reasoning-live.png');
    await threadButton('Thread 2').click();
    await send('quick thread');
    await completedReplies(1);
    assert.match(await $('.message.assistant').getText(), /Agent completed/);
    await browser.waitUntil(async () => (await threadStatus('Thread 2')).includes('idle'));
    await expandWorked();
    const reasoning = await $('.reasoning-trace');
    assert.equal(await reasoning.getAttribute('open'), null, 'reasoning collapses after the turn');
    assert.match(await reasoning.$('summary').getText(), /Thought/);
    assert.ok(!(await reasoning.$('.reasoning-text').isExisting()), 'collapsed body is gone');
    await browser.saveScreenshot('test-results/reasoning-collapsed.png');
    await reasoning.$('summary').click();
    await reasoning.$('.reasoning-text').waitForDisplayed();
    assert.match(await reasoning.$('.reasoning-text').getText(), /Checking what the user asked/);
    const headers = await $$('.reasoning-trace summary').map((header) => header.getText());
    assert.ok(
      headers.every((text) => !/Thinking/.test(text)),
      headers.join('|'),
    );
    await browser.saveScreenshot('test-results/reasoning.png');
    assert.match(await threadStatus('Thread 1'), /Working/);
    await message().setValue('Draft that survives a thread switch');
    await threadButton('Thread 2').$('[aria-label="Unsent draft"]').waitForExist();
    await threadButton('Thread 3').click();
    assert.equal(
      await threadButton('Thread 2').$('[aria-label="Unsent draft"]').isExisting(),
      true,
    );
    await threadButton('Thread 2').click();
    assert.equal(await message().getValue(), 'Draft that survives a thread switch');
    await message().setValue('   ');
    await threadButton('Thread 2').$('[aria-label="Idle"]').waitForExist();
    await message().setValue('');
    const byTitle = async (title) =>
      (await invoke('snapshot')).threads.find((t) => t.title === title);
    assert.equal((await byTitle('Thread 2')).unread, false, 'a reply seen in view is read');
    await invoke('act', { action: { action: 'stop', id: (await byTitle('Thread 1')).id } });
    await browser.waitUntil(async () => (await threadStatus('Thread 1')).includes('idle'));
    assert.equal((await byTitle('Thread 1')).unread, false, 'stopping progress stays read');
    await invoke('act', {
      action: {
        action: 'send',
        id: (await byTitle('Thread 1')).id,
        prompt: 'quick background reply',
        skills: [],
        attachments: [],
      },
    });
    await browser.waitUntil(async () => {
      const thread = await byTitle('Thread 1');
      return thread.status === 'idle' && thread.unread;
    });
    await threadButton('Thread 1').$('[aria-label="Unread"]').waitForExist();
    const unread = await indicator();
    assert.equal(unread.animation, 'none');
    assert.equal(unread.circles, 1);
    assert.equal(unread.paths, 0);
    assert.deepEqual(unread.geometry, idle.geometry);
    assert.notEqual(unread.color, idle.color);
    const [red, green, blue] = unread.color.match(/[\d.]+/g).map(Number);
    assert.ok(blue > red && blue > green, `unread indicator is blue: ${unread.color}`);
    await browser.saveScreenshot('test-results/thread-indicators.png');
    assert.equal((await byTitle('Thread 2')).unread, false);
    await threadButton('Thread 1').click();
    await browser.waitUntil(async () => (await byTitle('Thread 1')).unread === false);
    await threadButton('Thread 1').$('[aria-label="Unread"]').waitForExist({ reverse: true });
    assert.deepEqual(await indicator(), idle);
  });

  it('routes approvals to their thread and sends the saved plan when Build is clicked', async () => {
    await threadButton('Thread 3').click();
    await send('approval please');
    await $('button=Allow once').waitForDisplayed();
    await threadButton('Thread 4').click();
    await send('approval please');
    await $('button=Decline').waitForDisplayed();
    await steer('also check the logs');
    await browser.waitUntil(async () => (await $$('.message.user')).length === 2);
    await completedReplies(2);
    const replies = await $$('.message.assistant').map((reply) => reply.getText());
    assert.match(replies[1], /Waiting for the running command/);
    assert.ok(await $('button=Decline').isDisplayed(), 'the pending approval survives a steer');
    assert.match(await threadStatus('Thread 4'), /waiting/);
    await $('button=Decline').click();
    await browser.waitUntil(async () => (await threadStatus('Thread 4')).includes('idle'));
    assert.match(await threadStatus('Thread 3'), /waiting/);
    await threadButton('Thread 3').click();
    await $('button=Allow once').click();
    await browser.waitUntil(async () => (await threadStatus('Thread 3')).includes('idle'));
    await expandWorked();
    const run = await $('.run-block');
    assert.equal(await run.$('.run-title').getText(), 'Echo the approval marker');
    assert.equal(await run.$('.run-programs').getText(), 'cd, echo, tee');
    assert.match(await run.$('.run-output.preview').getText(), /approval/);
    assert.ok(!(await run.$('.run-command').isExisting()), 'command hidden until expanded');
    await run.$('.run-header').click();
    assert.match(await run.$('.run-command').getText(), /echo approval/);
    await browser.saveScreenshot('test-results/run-block.png');
    await browser.getTitle();
    await run.$('.run-header').click();
    await browser.waitUntil(async () => (await threadStatus('Thread 3')).includes('idle'));
    assert.ok((await $$('.reasoning-trace')).length > 0);
    assert.equal(
      (await $$('div.reasoning-trace')).length,
      0,
      'all reasoning headers remain expandable',
    );
    const thinking = await $$('.reasoning-trace').map((trace) => trace.getText());
    assert.ok(
      thinking.every((text) => !/Thinking/.test(text)),
      thinking.join('|'),
    );
    await send('Plan the change');
    await browser.waitUntil(async () => (await threadStatus('Thread 3')).includes('idle'));
    assert.equal((await $$('button=Open as plan')).length, 0, 'replies carry no plan buttons');
    const plannedSnapshot = await invoke('snapshot');
    const planned = plannedSnapshot.threads.find((t) => t.title === 'Thread 3');
    await invoke('workflow', {
      threadId: planned.id,
      operation: 'create_plan',
      input: {
        name: 'Result',
        plan: '# Result\n\nBound the retries.',
        overview: 'Bound the retries',
        todos: [],
      },
    });
    const records = await invoke('workflow', {
      threadId: planned.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(records.artifacts.length, 1);
    await browser.waitUntil(async () => (await $('.document-body h1').getText()) === 'Result', {
      timeoutMsg: 'a new plan opens in the Plans pane',
    });

    await browser.waitUntil(async () => (await threadStatus('Thread 3')).includes('idle'));
    await tabAction('Build plan');
    await browser.waitUntil(async () => (await $$('.message.user')).length === 3);
    const builtRequest = (await $$('.message.user .user-text')).at(-1);
    assert.equal(await builtRequest.$('h1').getText(), 'Result');
    assert.ok((await builtRequest.getText()).includes('Bound the retries.'));
    assert.equal(await builtRequest.$('.plan-tasks').isExisting(), false);
    assert.equal(
      await builtRequest.$('.markdown-code-block pre code.language-json').isExisting(),
      false,
    );
    await browser.waitUntil(async () => (await threadStatus('Thread 3')).includes('idle'));
  });

  it('refreshes real Markdown files and restores the UI from SQLite', async () => {
    await threadButton('Thread 2').click();
    await message().setValue('Draft that survives a restart');
    const drafted = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Thread 2',
    );
    await browser.waitUntil(
      async () => (await localDraft(drafted.id)) === 'Draft that survives a restart',
    );
    await threadButton('Thread 5').click();
    const file = join(workspace, 'README.md');
    const before = await invoke('snapshot');
    const thread = before.threads.find((thread) => thread.title === 'Thread 5');
    await invoke('act', { action: { action: 'open_document', id: thread.id, document: file } });
    await reloadApp();
    await $('.file-preview').waitForDisplayed();
    assert.match(await $('.file-preview').getText(), /Live document/);
    await writeFile(file, '# Changed on disk\n\nThe preview refreshed.\n');
    await browser.waitUntil(async () =>
      (await $('.file-preview').getText()).includes('Changed on disk'),
    );
    await threadButton('Thread 2').click();
    assert.equal(await message().getValue(), 'Draft that survives a restart');
    await message().setValue('');
    const snapshot = await invoke('snapshot');
    assert.equal(snapshot.threads.length, 5);
    assert.ok(snapshot.threads.every((thread) => thread.status === 'idle'));
  });

  it('recovers a crashed runtime and keeps completed conversations readable', async () => {
    await threadButton('Thread 5').click();
    await send('crash');
    await browser.waitUntil(async () => (await threadStatus('Thread 5')).includes('failed'));
    await send('Continue after the failure');
    await completedReplies(1);
    await browser.waitUntil(async () => (await threadStatus('Thread 5')).includes('idle'));
    await threadButton('Thread 2').click();
    assert.match(await $('.message.assistant').getText(), /Agent completed/);
  });
  it('organizes ten threads by priority, backlog, and hold without recency sorting', async () => {
    for (let index = 5; index < 10; index++) await create(`Thread ${index + 1}`);
    assert.equal((await $$('button.thread-select')).length, 10);
    const dropY = await browser.execute(() => {
      const row = [...document.querySelectorAll('.thread-row')][2];
      const box = row.getBoundingClientRect();
      const y = box.top + box.height / 2;
      const pointer = (type, clientY, node) =>
        node.dispatchEvent(
          new PointerEvent(type, {
            bubbles: true,
            button: 0,
            clientX: box.left + 20,
            clientY,
            pointerId: 1,
          }),
        );
      pointer('pointerdown', y, row.querySelector('.thread-select'));
      pointer('pointermove', y + 20, window);
      // Near Thread 5's lower edge: the middle third of a row opens a split view.
      pointer('pointermove', y + box.height * 2.45, window);
      return y + box.height * 2.45;
    });
    await $('.sidebar-drag-ghost').waitForExist();
    const projected = await browser.execute(() =>
      [...document.querySelectorAll('.sidebar-preview .thread-row .thread-label strong')].map(
        (row) => row.textContent,
      ),
    );
    assert.deepEqual(projected.slice(0, 6), [
      'Thread 1',
      'Thread 2',
      'Thread 4',
      'Thread 5',
      'Thread 3',
      'Thread 6',
    ]);
    await browser.execute(
      (clientY) =>
        window.dispatchEvent(
          new PointerEvent('pointerup', { bubbles: true, button: 0, pointerId: 1, clientY }),
        ),
      dropY,
    );
    await $('.sidebar-preview').waitForExist({ reverse: true });
    await browser.waitUntil(async () => (await invoke('snapshot')).threads[4].title === 'Thread 3');
    await dragThread('Thread 3', 'Thread 4', 'before');
    await browser.waitUntil(async () => (await invoke('snapshot')).threads[2].title === 'Thread 3');
    await dragThread('Thread 10', 'Thread 9', 'before');
    await browser.waitUntil(
      async () => (await invoke('snapshot')).threads[8].title === 'Thread 10',
    );
    await dragThread('Thread 1', 'Thread 3', 'after');
    await browser.waitUntil(async () => (await invoke('snapshot')).threads[2].title === 'Thread 1');
    let snapshot = await invoke('snapshot');
    assert.deepEqual(
      snapshot.threads.slice(0, 3).map((t) => t.title),
      ['Thread 2', 'Thread 3', 'Thread 1'],
    );
    await dragThread('Thread 1', 'Thread 2', 'before');
    await browser.waitUntil(async () => (await invoke('snapshot')).threads[0].title === 'Thread 1');
    snapshot = await invoke('snapshot');
    assert.equal(snapshot.threads[8].title, 'Thread 10');
    const held = snapshot.threads.find((thread) => thread.title === 'Thread 10');
    await invoke('act', {
      action: { action: 'set_hold', id: held.id, hold: 'Waiting for dependency' },
    });
    await threadButton('Thread 10').moveTo();
    await withThreadActions('Thread 10', () => $('button[aria-label="Backlog Thread 10"]').click());
    await $('.sidebar .placement-undo').waitForDisplayed();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === held.id).position === 0,
    );
    await browser.waitUntil(async () => !(await threadButton('Thread 10').isExisting()));
    await browser.keys([process.platform === 'darwin' ? 'Meta' : 'Control', 'z']);
    await browser.waitUntil(
      async () => {
        const target = (await invoke('snapshot')).threads.find((thread) => thread.id === held.id);
        return target.placement === 'active' && target.position === held.position;
      },
      { timeoutMsg: 'Keyboard Undo restores the sidebar position' },
    );
    await withThreadActions('Thread 10', () => $('button[aria-label="Backlog Thread 10"]').click());
    await browser.waitUntil(async () => !(await threadButton('Thread 10').isExisting()));
    await $('button*=Backlog').click();
    await threadButton('Thread 10').waitForDisplayed();
    assert.equal(await threadButton('Thread 10').$('.thread-indicator').isExisting(), false);
    assert.equal(
      (await invoke('snapshot')).threads.find((thread) => thread.id === held.id).hold,
      'Waiting for dependency',
    );
    assert.ok(!(await $('button[aria-label="Backlog Thread 10"]').isExisting()));
    await withThreadActions('Thread 10', () => $('button[aria-label="Retire Thread 10"]').click());
    assert.equal(await $('.placement-confirm').isExisting(), false);
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.title === 'Thread 10').placement ===
        'retired',
    );
    await $('button*=Retired').click();
    await withThreadActions('Thread 10', () => $('button[aria-label="Backlog Thread 10"]').click());
    await $('.sidebar .placement-undo').waitForDisplayed();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.title === 'Thread 10').placement ===
        'backlog',
    );
    await browser.execute(() => {
      const style = document.createElement('style');
      style.id = 'reveal';
      style.textContent = '.thread-actions { display: flex !important }';
      document.head.append(style);
    });
    await browser.saveScreenshot('test-results/thread-actions.png');
    await browser.execute(() => document.getElementById('reveal')?.remove());
    await reloadApp();
    await $('button.new-thread').waitForDisplayed();
    snapshot = await invoke('snapshot');
    assert.equal(
      snapshot.threads.find((t) => t.title === 'Thread 10').hold,
      'Waiting for dependency',
    );
    assert.equal(snapshot.threads.find((t) => t.title === 'Thread 10').placement, 'backlog');
  });

  it('marks explicit notifications unread while tools are pending and preserves them across tool wakes', async () => {
    await create('Unread tool reply');
    const id = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Unread tool reply',
    ).id;
    const target = async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.id === id);
    await send('queue tool fixture');
    await $('button=Allow once').waitForDisplayed();
    await $('button=Allow once').click();
    await completedReplies(1);
    assert.equal((await target()).unread, false);
    await create('Unread observer');
    await invoke('act', {
      action: {
        action: 'send',
        delivery: 'steer',
        id,
        prompt: 'background notification fixture',
        skills: [],
        attachments: [],
      },
    });
    await browser.waitUntil(async () => {
      const thread = await target();
      return thread.waitingOnTools && thread.unread;
    });
    assert.equal((await target()).status, 'running');
    assert.equal((await target()).unread, true);
    await threadButton('Unread tool reply').$('.thread-unread-dot').waitForExist();
    assert.match(
      await threadButton('Unread tool reply').$('.thread-indicator').getAttribute('aria-label'),
      /Waiting on 1 tool · Unread/,
    );
    await reloadApp();
    await threadButton('Unread tool reply').$('.thread-unread-dot').waitForExist();
    const gate = new globalThis.URL(
      '/test/gates/queue-tool',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    const released = await fetch(gate, {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    assert.equal(released.status, 204);
    await browser.waitUntil(async () => (await target()).status === 'idle');
    assert.equal((await target()).unread, true, 'the tool wake must not mark the reply read');
    await threadButton('Unread tool reply').click();
    await browser.waitUntil(async () => !(await target()).unread);
    await completedReplies(2);
    assert.equal(
      await threadButton('Unread tool reply').$('.thread-indicator.unread').isExisting(),
      false,
    );
  });

  it('watches a PR through the agent and merges it on request', async () => {
    const url = 'https://github.com/river-pilot/repo/pull/43';
    const forge = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    forge[url] = {
      id: 'PR_43',
      url,
      number: 43,
      title: 'Retry policy',
      state: 'OPEN',
      isDraft: false,
      headRefName: 'work/43',
      headRefOid: 'commit-43',
      baseRefName: 'trunk',
      reviewDecision: 'REVIEW_REQUIRED',
      mergeable: 'MERGEABLE',
      mergeStateStatus: 'BLOCKED',
      mergedAt: null,
      statusCheckRollup: [
        {
          name: 'test',
          status: 'IN_PROGRESS',
          conclusion: '',
          detailsUrl: 'https://github.com/river-pilot/repo/actions/runs/1/job/2',
        },
      ],
      reviews: [],
      comments: [],
      reviewThreads: [],
    };
    await writeForge(forge);
    await threadButton('Thread 7').click();
    const owner = (await invoke('snapshot')).threads.find((t) => t.title === 'Thread 7');
    await invoke('workflow', { threadId: owner.id, operation: 'attach_pr', input: { url } });
    await send(`watch the pr ${url}`);
    // The reader opens the live span to watch the call.
    await browser.waitUntil(async () => {
      await openSpans();
      return $('.pr-tool-toggle*=Watching').isDisplayed();
    });
    const prToggle = $('.pr-tool-toggle*=Watching');
    const prLine = $('.pr-tool-line');
    assert.equal(await prLine.getAttribute('aria-busy'), 'true');
    const workId = await browser.execute(
      () => document.querySelector('.pr-tool-line').closest('.work-block').dataset.itemId,
    );
    const prLink = prLine.$('.pr-tool-link');
    assert.equal(await prLink.getText(), 'PR #43');
    assert.equal(await prLink.getAttribute('href'), url);
    await browser.execute(() => {
      const fetch = window.fetch;
      const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
      window.prLinkOpens = [];
      window.fetch = (input, options) => {
        if (input === endpoint) {
          window.prLinkOpens.push(JSON.parse(options.body).url);
          return Promise.resolve(
            new window.Response('null', {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          );
        }
        return fetch(input, options);
      };
      window.restorePrLinkFetch = () => {
        window.fetch = fetch;
      };
    });
    // Tool links select the PR in the thread's PRs tab (#31982). The browser
    // action in #33044 belongs to the chat link's hover card.
    const selectedPr = `.thread-prs-inspector a[href="${url}"]`;
    try {
      assert.equal(await prToggle.getAttribute('aria-expanded'), 'false');
      await prLink.click();
      await $(selectedPr).waitForDisplayed();
      assert.equal(await prToggle.getAttribute('aria-expanded'), 'false');
      await $('button.close-tab[aria-label="Close PRs"]').click();
      await $(selectedPr).waitForExist({ reverse: true });
      await prToggle.click();
      assert.equal(await prToggle.getAttribute('aria-expanded'), 'true');
      await prLink.click();
      await $(selectedPr).waitForDisplayed();
      assert.deepEqual(await browser.execute(() => window.prLinkOpens), []);
      assert.equal(await prToggle.getAttribute('aria-expanded'), 'true');
      await prToggle.click();
      assert.equal(await prToggle.getAttribute('aria-expanded'), 'false');
    } finally {
      await browser.execute(() => window.restorePrLinkFetch());
    }
    const thread = (await invoke('snapshot')).threads.find((t) => t.title === 'Thread 7');
    await browser.waitUntil(
      async () => {
        const details = await invoke('workflow', {
          threadId: thread.id,
          operation: 'details',
          input: { view: 'full' },
        });
        return details.prs.some((pr) => pr.url === url && pr.checks === 'pending');
      },
      {
        timeoutMsg:
          'DEBUG ' +
          JSON.stringify(
            await invoke('workflow', {
              threadId: thread.id,
              operation: 'details',
              input: { view: 'full' },
            }).then((d) => d.prs),
          ) +
          ' ' +
          (await $('.messages').getText()),
      },
    );
    await completedReplies(1);
    assert.match(
      await $('.message.assistant').getText(),
      /Waiting for the running command/,
      'the model ends its turn while the watch runs',
    );
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        return (
          snapshot.threads.find((candidate) => candidate.id === thread.id).waitingOnTools &&
          (await readTranscript(invoke, thread.id)).some(
            (item) => item.tool?.name === 'watch_pr' && item.state === 'running',
          )
        );
      },
      { timeoutMsg: 'the model did not yield to the running PR watch' },
    );
    assert.equal((await $$('.message.assistant')).length, 1, 'the watch is still waiting');
    forge[url].statusCheckRollup[0] = {
      ...forge[url].statusCheckRollup[0],
      status: 'COMPLETED',
      conclusion: 'SUCCESS',
    };
    forge[url].reviewThreads = [
      {
        isResolved: false,
        isOutdated: false,
        path: 'src/lib.rs',
        line: 4,
        comments: [
          {
            author: { login: 'review-bot' },
            body: 'Handle the empty case.',
            createdAt: new Date().toISOString(),
            url: `${url}#discussion_r1`,
          },
        ],
      },
    ];
    await writeForge(forge);
    await completedReplies(2, {
      timeout: 20_000,
      timeoutMsg: 'the watch result did not produce a completed reply',
    });
    const reply = await $$('.message.assistant')[1].getText();
    assert.match(
      reply,
      /checks_settled|new_comments/,
      'the watch woke on the first change it saw (the fake serves the PR and its threads from two reads)',
    );
    assert.match(reply, /Handle the empty case|"state":"passed"/);
    const completedWork = $(`.work-block[data-item-id="${workId}"]`);
    if ((await completedWork.getAttribute('open')) === null)
      await completedWork.$('summary').click();
    await $('.pr-tool-toggle*=Watched').waitForDisplayed();
    assert.equal(await $('.pr-tool-line').getAttribute('aria-busy'), 'false');
    await browser.waitUntil(async () => (await threadStatus('Thread 7')).includes('idle'));
    // Let the agent finish its waiting reply before approving each merge request.
    const requestMerge = async (waitingReply) => {
      await send(`merge the pr ${url}`);
      await completedReplies(waitingReply);
      await $('button=Allow once').click();
      await completedReplies(waitingReply + 1);
      await browser.waitUntil(async () => (await threadStatus('Thread 7')).includes('idle'));
    };
    await requestMerge(3);
    const armed = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    assert.equal(armed[url].state, 'OPEN', 'a PR awaiting its review is armed, not merged');
    assert.deepEqual(armed[url].mergedWith, ['--squash', '--auto']);
    let details = await invoke('workflow', {
      threadId: thread.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.prs.find((pr) => pr.url === url).autoMerge.enabledBy, 'river-pilot');

    delete armed[url].autoMergeRequest;
    armed[url].reviewDecision = 'APPROVED';
    armed[url].mergeStateStatus = 'CLEAN';
    await writeForge(armed);
    await requestMerge(5);
    const merged = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'))[url];
    assert.equal(merged.state, 'MERGED');
    assert.deepEqual(merged.mergedWith, ['--squash', '--delete-branch']);
    details = await invoke('workflow', {
      threadId: thread.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.prs.find((pr) => pr.url === url).state, 'MERGED');
  });

  it('creates plans in the requesting thread through normal requests', async () => {
    for (const title of ['Thread 6', 'Thread 7']) {
      await threadButton(title).click();
      await send('record fixture');
      const thread = (await invoke('snapshot')).threads.find((t) => t.title === title);
      let details;
      await browser.waitUntil(async () => {
        details = await invoke('workflow', {
          threadId: thread.id,
          operation: 'details',
          input: { view: 'full' },
        });
        return details.artifacts.length > 0;
      });
      assert.equal(details.artifacts.length, 1);
      assert.equal(details.artifacts[0].threadId, thread.id);
      assert.equal(details.artifacts[0].kind, 'plan');
      await browser.waitUntil(async () => (await threadStatus(title)).includes('idle'));
    }
  });

  it('edits and exports one versioned Markdown source', async () => {
    await threadButton('Thread 6').click();
    await openView('Plans');
    await openView('Plans');
    await $('[aria-label="New plan"]').click();
    await renameEditor('Retry plan');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
      '# Finding\n\nThe scheduler retries twice.',
    );
    await saveEditor();
    await tabAction('Open preview');
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    await tabAction('Open editor');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
      '# Finding\n\nThe scheduler retries three times.',
    );
    await saveEditor();
    await tabAction('Open preview');
    await browser.waitUntil(async () =>
      (await $('.workspace-panel:not([hidden]) .plan-preview').getText()).includes('three times'),
    );
    assert.equal((await $$('.document-pane header select')).length, 0);
    await browser.saveScreenshot('test-results/plan-viewer.png');
    const thread = (await invoke('snapshot')).threads.find((t) => t.title === 'Thread 6');
    const details = await invoke('workflow', {
      threadId: thread.id,
      operation: 'details',
      input: { view: 'full' },
    });
    const plan = details.artifacts.find((a) => a.title === 'Retry plan');
    const revisions = await invoke('workflow', {
      threadId: thread.id,
      operation: 'revisions',
      input: { id: plan.id },
    });
    assert.match(revisions[1].text, /twice/);
    assert.match(revisions[0].text, /three times/);
    const paths = await invoke('workflow', { threadId: thread.id, operation: 'export' });
    assert.ok(!paths.directory.startsWith(workspace));
    assert.match(await readFile(paths.record, 'utf8'), /three times/);
    const archive = JSON.parse(await readFile(paths.manifest, 'utf8'));
    assert.equal(archive.artifactRevisions.length, 3);
    await openView('Plans');
    await $('[aria-label="New plan"]').click();
    await renameEditor('Second plan');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
      '# Second\n\nAnother plan.',
    );
    await saveEditor();
    await browser.waitUntil(
      async () => (await $('.editor-tab.active [role=tab]').getText()) === 'Second plan',
    );
    await openView('Plans');
    await $('.plan-index').waitForDisplayed();
    const rows = await $$('.plan-index .file-list-entry');
    assert.ok(rows.length >= 2, `every plan is listed: ${rows.length}`);
    for (const row of rows) {
      await row.$('button[aria-haspopup="menu"]').click();
      await $('.action-menu').$('button=Move to Trash').waitForDisplayed();
      await browser.keys('Escape');
    }
    await browser.saveScreenshot('test-results/plan-picker.png');
    await browser.keys('Escape');
  });

  it('tracks stacked PRs, rejects a second owner, and reports completed outcomes once', async () => {
    // A thread's PRs are attached by its agent and listed on the sidebar's Pull requests page.
    const snapshot = await invoke('snapshot');
    const owner = snapshot.threads.find((t) => t.title === 'Thread 6');
    const other = snapshot.threads.find((t) => t.title === 'Thread 7');
    for (const number of [41, 42])
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'attach_pr',
        input: { url: `https://github.com/river-pilot/repo/pull/${number}` },
      });
    await assert.rejects(
      invoke('workflow', {
        threadId: other.id,
        operation: 'attach_pr',
        input: { url: 'https://github.com/river-pilot/repo/pull/41' },
      }),
      /already belongs/,
    );
    await $('.destinations [data-destination="prs"]').click();
    const rows = () => $$('.prs-list .prs-row');
    await browser.waitUntil(async () => (await rows()).length === 2, {
      timeoutMsg: 'the Pull requests page never listed both PRs',
    });
    const forge = JSON.parse(await readFile(process.env.RIVER_PILOT_TEST_FORGE, 'utf8'));
    forge['https://github.com/river-pilot/repo/pull/41'].state = 'MERGED';
    forge['https://github.com/river-pilot/repo/pull/41'].mergedAt = new Date().toISOString();
    forge['https://github.com/river-pilot/repo/pull/42'].headRefOid = 'new-head';
    forge['https://github.com/river-pilot/repo/pull/42'].statusCheckRollup = [
      { status: 'COMPLETED', conclusion: 'FAILURE' },
    ];
    await writeForge(forge);
    await $('.prs-page').$('button=Refresh').click();
    // The merged one leaves the open list; the failed one stays.
    await browser.waitUntil(
      async () =>
        (await rows()).length === 1 && (await (await rows())[0].getText()).includes('#42'),
      { timeoutMsg: 'the merged PR stayed among the open ones' },
    );
    await threadButton('Thread 6').click();
    await openView('Plans');
    await recordMenu('Add result…');
    await $('[aria-label="Milestone title"]').setValue('Fixed scheduler retry count');
    await choose('Milestone kind', 'bug');
    await $('[aria-label="Milestone area"]').setValue('scheduler');
    await $('[aria-label="Milestone evidence"]').setValue(
      'https://github.com/river-pilot/repo/pull/41\nartifact:retry-benchmark',
    );
    await $('button=Save result').click();
    await openView('Work Log');
    await $('.work-entry').waitForDisplayed();
    const layout = await browser.execute(() => {
      const header = document.querySelector('.thread-header').getBoundingClientRect();
      return {
        header: header.top,
        composer: document.querySelector('.composer').getBoundingClientRect().bottom,
        height: window.innerHeight,
      };
    });
    assert.ok(layout.header >= 0 && layout.composer <= layout.height, JSON.stringify(layout));
    await $('.title-bar').moveTo();
    const scrollbars = await browser.execute(() => {
      const app = document.querySelector('.app');
      const messages = document.querySelector('.messages');
      const original = app.style.cssText;
      const spacer = document.createElement('div');
      spacer.style.height = '2000px';
      messages.append(spacer);
      try {
        return [
          [1000, 700],
          [660, 420],
          [1000, 700],
        ].map(([width, height]) => {
          app.style.width = `${width}px`;
          app.style.height = `${height}px`;
          messages.scrollTop = 100;
          const bounds = messages.getBoundingClientRect();
          return {
            gutter: messages.parentElement.clientWidth - messages.clientWidth,
            thumb: window.getComputedStyle(document.querySelector('.chat-scrollbar-thumb'))
              .backgroundColor,
            scrolled: messages.scrollTop,
            withinWindow:
              bounds.right <= app.getBoundingClientRect().right && bounds.bottom <= height,
          };
        });
      } finally {
        spacer.remove();
        app.style.cssText = original;
      }
    });
    for (const scrollbar of scrollbars) {
      assert.equal(scrollbar.gutter, 10, JSON.stringify(scrollbar));
      assert.notEqual(scrollbar.thumb, 'rgba(0, 0, 0, 0)');
      assert.ok(scrollbar.scrolled > 0 && scrollbar.withinWindow, JSON.stringify(scrollbar));
    }
    await $('button[aria-label="Context used"]').click();
    await $('.context-usage').waitForDisplayed();
    assert.match(await $('.context-usage').getText(), /Compaction runs at/);
    assert.doesNotMatch(
      await $('.context-usage').getText(),
      /≈/,
      'after a response the meter shows the reported usage, not an estimate',
    );
    const stats = (
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'details',
        input: { view: 'full' },
      })
    ).stats;
    assert.equal(stats.usage.estimated, false);
    await browser.saveScreenshot('test-results/desktop.png');
    await browser.keys('Escape');
    await $('.context-usage').waitForExist({ reverse: true });
    await menuEvent('river-pilot-all-work');
    await $('.conversation .work-entry').waitForDisplayed();
    const entries = await $$('.conversation .work-entry').map((entry) => entry.getText());
    assert.equal(entries.length, 2, entries.join(' | '));
    assert.equal(entries.filter((text) => /Fixed scheduler retry count/.test(text)).length, 1);
    const completed = await invoke('workflow', {
      threadId: owner.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(completed.prs.length, 2);
    assert.deepEqual(completed.milestones[0].evidence, [
      'https://github.com/river-pilot/repo/pull/41',
      'artifact:retry-benchmark',
    ]);
  });

  it('lists Cursor session names instead of prompts and imports with the selected name', async () => {
    await openDialog('');
    await $('summary*=Import a session (2)').waitForDisplayed();
    await $('summary*=Import a session').click();
    const title = 'Investigate Cursor rendering';
    await $('[aria-label="Search sessions"]').setValue('CURSOR');
    await browser.waitUntil(async () => (await $$('.import-sessions li')).length === 1);
    const cursor = await $('.import-sessions').$(`button*=${title}`);
    await cursor.waitForDisplayed();
    assert.equal(await $('.import-sessions').$('button*=Imported from Cursor').isExisting(), false);
    await cursor.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === title);
    assert.match(await $('.message.user').getText(), /Imported from Cursor/);
    assert.match(await $('.message.assistant').getText(), /Cursor reply/);
  });

  it('imports a Codex rollout for the workspace as a thread with its history', async () => {
    await openDialog('Imported');
    await $('summary*=Import a session (2)').waitForDisplayed();
    await $('summary*=Import a session').click();
    await $('[aria-label="Search sessions"]').setValue('explain the README');
    await browser.waitUntil(async () => (await $$('.import-sessions li')).length === 1);
    const codex = await $('.import-sessions').$('button*=explain the README');
    assert.match(await codex.getText(), /codex/i);
    await codex.click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Imported');
    assert.match(await $('.message.user').getText(), /explain the README/);
    await expandWorked();
    assert.match(await $('.message.tool').getText(), /cat/);
    await browser.saveScreenshot('test-results/transcript.png');
    assert.match(await $('.message.assistant').getText(), /one heading/);
    const thread = (await invoke('snapshot')).threads.find((t) => t.title === 'Imported');
    assert.ok(thread.cwd.endsWith('/workspace'), thread.cwd);
    const details = await invoke('workflow', {
      threadId: thread.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.ok(details.journal.some((entry) => entry.kind === 'import'));
    await send('Continue from here');
    await completedReplies(2);
    await browser.waitUntil(async () => (await threadStatus('Imported')).includes('idle'));
  });

  it('creates a worktree in the background and shows it in the status bar', async () => {
    await openDialog('Fresh worktree');
    assert.equal(await $('[aria-label="Workspace"]').getValue(), 'new');
    await $('.worktree-plan summary').waitForExist();
    await browser.waitUntil(async () =>
      (await $('.worktree-plan summary').getText()).includes('river-pilot/fresh-worktree'),
    );
    await $('.worktree-plan summary').click();
    assert.equal(
      await $('[aria-label="Worktree destination"]').getAttribute('placeholder'),
      join(worktreeRoot, 'workspace-fresh-worktree'),
    );
    await $('button=Create thread').click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Fresh worktree');
    const byTitle = async () =>
      (await invoke('snapshot')).threads.find((t) => t.title === 'Fresh worktree');
    const created = await byTitle();
    assert.equal(created.model, 'openai/gpt-5.5');
    await browser.waitUntil(async () => (await byTitle()).setup === undefined, {
      timeout: 30_000,
      timeoutMsg: 'worktree setup did not finish',
    });
    const ready = await byTitle();
    assert.equal(ready.cwd, join(worktreeRoot, 'workspace-fresh-worktree'));
    await browser.waitUntil(async () =>
      (await $('.status-bar').getText()).includes('river-pilot/fresh-worktree'),
    );
    const details = await invoke('workflow', {
      threadId: created.id,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.workspaces[0].dirty, false);
    assert.equal(details.workspaces[0].branch, 'river-pilot/fresh-worktree');
    assert.ok(details.journal.some((entry) => entry.kind === 'worktree'));
    assert.equal(
      await readFile(join(ready.cwd, 'README.md'), 'utf8'),
      '# Live document\n\nFirst revision.\n',
      'the worktree starts from the remote default branch, not the dirty checkout',
    );
  });

  it('refuses an existing folder and reports an existing branch as a failed setup', async () => {
    await openDialog('Fresh worktree');
    await $('.worktree-plan summary').waitForExist();
    await $('button=Create thread').click();
    await $('.new-thread-form [role="alert"]').waitForDisplayed();
    assert.match(await $('.new-thread-form [role="alert"]').getText(), /already exists/);
    const sameTitle = async () =>
      (await invoke('snapshot')).threads.filter((t) => t.title === 'Fresh worktree');
    assert.equal((await sameTitle()).length, 1, 'no thread is created for a taken folder');
    await $('.worktree-plan summary').click();
    await $('[aria-label="Worktree destination"]').setValue(
      join(dirname(workspace), 'workspace-fresh-worktree-again'),
    );
    await $('button=Create thread').click();
    await browser.waitUntil(async () => (await sameTitle()).length === 2);
    const clashing = (await sameTitle())[1];
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === clashing.id).setup?.state ===
        'failed',
      { timeout: 30_000, timeoutMsg: 'the clash was not reported' },
    );
    await $('.status-bar [role="alert"]').waitForDisplayed();
    assert.match(await $('.status-bar [role="alert"]').getText(), /already exists/);
    assert.equal(
      (await invoke('snapshot')).threads.find((t) => t.id === clashing.id).cwd,
      workspace,
      'a failed setup leaves the thread in the checkout it started in',
    );
    await browser.saveScreenshot('test-results/worktree-clash.png');
    assert.ok(await $('[aria-label="Retry workspace setup"]').isDisplayed());
    const originalSize = await browser.getWindowSize();
    try {
      await resizeWindow(420, originalSize.height);
      const narrow = await browser.execute(() => {
        const rect = (selector) => {
          const { left, right, width } = document.querySelector(selector).getBoundingClientRect();
          return { left, right, width };
        };
        return {
          bar: rect('.status-bar'),
          pin: rect('.status-pin'),
          retry: rect('[aria-label="Retry workspace setup"]'),
          dismiss: rect('[aria-label="Dismiss workspace setup failure"]'),
        };
      });
      assert.ok(
        narrow.retry.width > 0 &&
          narrow.retry.left >= narrow.bar.left &&
          narrow.retry.right <= narrow.pin.left,
        `Retry clipped at 420px: ${JSON.stringify(narrow)}`,
      );
      assert.ok(
        narrow.dismiss.width > 0 &&
          narrow.dismiss.left >= narrow.bar.left &&
          narrow.dismiss.right <= narrow.pin.left,
        `Dismiss clipped at 420px: ${JSON.stringify(narrow)}`,
      );
    } finally {
      await resizeWindow(originalSize.width, originalSize.height);
    }
    await send('Run only after workspace recovery');
    await browser.waitUntil(async () => {
      const thread = (await invoke('snapshot')).threads.find((t) => t.id === clashing.id);
      return thread.status === 'failed' && thread.queuePaused;
    });
    const blocked = await invoke('snapshot');
    const queued = blocked.queued.filter((item) => item.threadId === clashing.id);
    assert.equal(queued.length, 1);
    assert.equal(queued[0].state, 'queued');
    assert.equal(
      (await readTranscript(invoke, clashing.id)).filter((item) => item.kind === 'assistant')
        .length,
      0,
    );
    const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'), {
      readOnly: true,
    });
    try {
      const accepted = db
        .prepare(
          "SELECT count(*) AS count FROM events WHERE thread_id=? AND json_extract(body,'$.kind')='modelItem'",
        )
        .get(clashing.id);
      assert.equal(accepted.count, 0, 'failed setup must not reach the agent runtime');
    } finally {
      db.close();
    }
    await invoke('workflow', {
      threadId: clashing.id,
      operation: 'bind',
      input: { cwd: workspace },
    });
    await browser.waitUntil(
      async () => {
        const thread = (await invoke('snapshot')).threads.find((t) => t.id === clashing.id);
        return thread.setup === undefined && thread.cwd === workspace;
      },
      { timeoutMsg: 'Background workspace recovery did not finish' },
    );
    const recovered = (await invoke('snapshot')).threads.find((t) => t.id === clashing.id);
    assert.equal(recovered.setup, undefined);
    assert.equal(recovered.queuePaused, true, 'rebinding does not silently start queued work');
    await invoke('act', {
      action: { action: 'send_queued', id: clashing.id, request: queued[0].id, delivery: 'now' },
    });
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return (
        snapshot.threads.find((t) => t.id === clashing.id).status === 'idle' &&
        (await readTranscript(invoke, clashing.id)).some((item) => item.kind === 'assistant')
      );
    });
    await invoke('act', {
      action: { action: 'set_placement', id: clashing.id, placement: 'retired' },
    });
  });

  it('shares a worktree another thread uses and switches models from the palette', async () => {
    await openDialog('Second tenant');
    await browser.keys('Escape');
    await $('.new-thread-form').waitForExist({ reverse: true });
    await contextMenu('button.new-thread');
    assert.equal(
      await $('[aria-label="Thread name"]').getValue(),
      'Second tenant',
      'the dialog keeps what was typed',
    );
    await $('[aria-label="Workspace"]').waitForExist();
    await browser.waitUntil(async () =>
      (await $('[aria-label="Workspace"]').getText()).includes('used by'),
    );
    const owned = (
      await invoke('workflow', {
        threadId: '',
        operation: 'worktrees',
        input: { project: workspace },
      })
    ).find((worktree) => worktree.owner);
    await choose('Workspace', owned.path);
    await browser.saveScreenshot('test-results/new-thread.png');
    await $('button=Create thread').click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Second tenant');
    await $('button[aria-label="Model"]').click();
    await $('button[aria-label="All models"]').click();
    await $('[aria-label="Model search"]').waitForDisplayed();
    await browser.waitUntil(async () => (await $$('.palette [role="option"]')).length >= 2);
    const options = await $$('.palette [role="option"] strong').map((o) => o.getText());
    assert.ok(options.includes('GPT-5.5 Mini'), options.join(','));
    assert.ok(!options.includes('whisper-1'), options.join(','));
    assert.ok(!options.includes('gpt-5.5-2026-03-01'), options.join(','));
    const listed = await browser.execute(() =>
      [...document.querySelectorAll('.palette [role="listbox"] > li')].map(
        (row) =>
          [...row.querySelectorAll(':scope > strong, :scope > small')]
            .map((part) => part.textContent)
            .join(' · ') || row.firstChild.textContent,
      ),
    );
    // Each provider's models under its name, in the configured order; a
    // signed-out ChatGPT offers none. A recent model names its provider.
    assert.deepEqual(listed, [
      'recent',
      'GPT-5.5 · OpenAI',
      'OpenAI',
      'GPT-6.2 Astra',
      'GPT-5.5 Mini',
      'GLM 5.3 Flash',
      'Anthropic',
      'Claude Fable 5.1',
      'Google',
      'Gemini 4 Argon',
    ]);
    await browser.saveScreenshot('test-results/palette.png');
    assert.equal(
      (await $$('.palette-errors li[role="alert"]')).length,
      0,
      'local provider listings have no errors',
    );
    // Signing in is available without leaving the model picker.
    await $('.palette-errors button[aria-label="Sign in to ChatGPT"]').waitForClickable();
    assert.equal((await $$('.palette-errors li[role="status"]')).length, 1);
    await $('[aria-label="Reasoning effort"]').$('button=low').click();
    await $('[aria-label="Model search"]').setValue('mini');
    await browser.keys('Enter');
    await browser.waitUntil(async () =>
      (await $('button[aria-label="Model"]').getText()).includes('GPT-5.5 Mini'),
    );
    const thread = (await invoke('snapshot')).threads.find((t) => t.title === 'Second tenant');
    assert.equal(thread.model, 'openai/gpt-5.5-mini');
    assert.equal(thread.effort, 'low');
    assert.equal(thread.window, 0);
    await $('button[aria-label="Model"]').click();
    await $('button[aria-label="All models"]').click();
    await $('[aria-label="Model search"]').waitForDisplayed();
    await $('[aria-label="Model search"]').setValue('gpt-5.5');
    await $('[aria-label="Context window"]').$('button=1M').click();
    await browser.execute(() => document.querySelector('[aria-label="Model search"]').focus());
    await browser.keys('Enter');
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.title === 'Second tenant').model ===
        'openai/gpt-5.5',
    );
    const widened = (await invoke('snapshot')).threads.find((t) => t.title === 'Second tenant');
    assert.equal(widened.model, 'openai/gpt-5.5');
    assert.equal(widened.contextWindow, 1_000_000);
    assert.equal(widened.window, 0);
  });

  it('returns to the prompt caret after every keyboard exit from the model picker', async () => {
    await message().setValue('beforeafter');
    await browser.execute(() => {
      const prompt = document.querySelector('textarea[aria-label="Message"]');
      prompt.focus();
      prompt.setSelectionRange(6, 6);
    });
    let inserted = '';
    for (const exit of ['Enter', 'Escape', 'hotkey']) {
      await browser.keys(['Meta', '/']);
      await browser.waitUntil(() => $('[aria-label="Model search"]').isFocused());
      await browser.keys(exit === 'hotkey' ? ['Meta', '/'] : exit);
      await $('.palette').waitForExist({ reverse: true });
      await browser.waitUntil(() => message().isFocused(), {
        timeoutMsg: `${exit} did not return focus to the prompt`,
      });
      assert.deepEqual(
        await browser.execute(() => {
          const prompt = document.querySelector('textarea[aria-label="Message"]');
          return [prompt.selectionStart, prompt.selectionEnd];
        }),
        [6 + inserted.length, 6 + inserted.length],
        `${exit} did not preserve the prompt caret`,
      );
      assert.equal(
        await browser.execute(() => document.execCommand('insertText', false, 'x')),
        true,
      );
      inserted += 'x';
      assert.equal(await message().getValue(), `before${inserted}after`);
    }
    await message().clearValue();
  });

  it('starts a quick thread instantly, names it from the first message, and renames from the menu', async () => {
    await threadButton('Second tenant').click();
    const before = (await invoke('snapshot')).threads.length;
    await $('button.new-thread').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).threads.length === before + 1);
    const quick = (await invoke('snapshot')).threads.find((t) => t.untitled);
    assert.ok(quick, 'a placeholder-titled thread exists');
    assert.equal(quick.cwd, workspace, 'quick threads live in the project checkout');
    assert.equal(quick.model, 'openai/gpt-5.5');
    await $(`.thread-row.selected[data-thread="${quick.id}"]`).waitForExist();
    assert.equal(await $('.title-bar h1').getText(), 'New thread');
    await browser.waitUntil(() => message().isFocused(), {
      timeoutMsg: 'a quick thread puts the caret in the composer',
    });
    await send('Why does the scheduler retry twice?');
    assert.equal(await message().getValue(), '', 'sending clears the composer at once');
    await browser
      .waitUntil(async () => (await $('.title-bar h1').getText()) === 'Scheduler retry policy')
      .catch(async (error) => {
        const shown = await browser.execute(
          (id) => ({
            heading: document.querySelector('.title-bar h1')?.textContent,
            row: document.querySelector(`.thread-row[data-thread="${id}"] .thread-label strong`)
              ?.textContent,
            queued: window.localStorage.getItem('river-pilot-pending-intents:hub'),
          }),
          quick.id,
        );
        const host = (await invoke('snapshot')).threads.find((thread) => thread.id === quick.id);
        throw new Error(
          `the model-generated title did not arrive: the window shows ${JSON.stringify(shown)}, the host has ${JSON.stringify({ title: host?.title, untitled: host?.untitled })}`,
          { cause: error },
        );
      });
    await browser.waitUntil(async () =>
      (await threadStatus('Scheduler retry policy')).includes('idle'),
    );
    assert.ok(await $('.message.user .bubble').isDisplayed());
    await send(
      `cleo [10:39 AM]\n${'In most cases we look at overall load, not the last replica.\n'.repeat(18)}what does "max gpus in operator" mean?`,
    );
    await browser.waitUntil(async () => (await $$('.pending-submission')).length === 0, {
      timeoutMsg: 'The long message was not acknowledged',
    });
    await browser.waitUntil(async () =>
      (await threadStatus('Scheduler retry policy')).includes('idle'),
    );
    await browser.waitUntil(async () => $('.message.user .show-more').isDisplayed(), {
      timeoutMsg: 'The persisted long message did not show its expansion control',
    });
    assert.match(await $$('.message.user .user-text')[1].getText(), /max gpus/);
    assert.ok(!(await $$('.message.user .user-text')[1].getText()).includes('**'));
    await browser.saveScreenshot('test-results/prompt-bubble.png');
    await $('.message.user .show-more').click();
    await browser.waitUntil(async () =>
      /Show less/.test(await $('.message.user .show-more').getText()),
    );
    await threadContextMenu('Scheduler retry policy');
    await $('.context-menu').$('button=Rename…').click();
    const field = await $('.thread-label input[aria-label="Thread name"]');
    await field.waitForDisplayed();
    await field.setValue('Scheduler retries');
    await browser.keys('Enter');
    await browser.waitUntil(
      async () => (await $('.title-bar h1').getText()) === 'Scheduler retries',
    );
    assert.equal(
      (await invoke('snapshot')).threads.find((t) => t.id === quick.id).cwd,
      workspace,
      'threads stay in the checkout until asked for a worktree',
    );
    // The heading updates optimistically. This direct host call must wait for
    // the rename to reach the daemon before deriving a worktree name from it.
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === quick.id)?.title ===
        'Scheduler retries',
      { timeoutMsg: 'The daemon did not persist the renamed thread' },
    );
    await invoke('workflow', { threadId: quick.id, operation: 'create_worktree' });
    await browser.waitUntil(
      async () => {
        const t = (await invoke('snapshot')).threads.find((t) => t.id === quick.id);
        return t.setup === undefined && t.cwd !== workspace;
      },
      { timeout: 30_000, timeoutMsg: 'New worktree did not rebind the thread' },
    );
    const provisioned = (await invoke('snapshot')).threads.find((t) => t.id === quick.id);
    assert.equal(provisioned.cwd, join(worktreeRoot, 'workspace-scheduler-retries'));
    await browser.waitUntil(async () =>
      (await $('.status-bar').getText()).includes('river-pilot/scheduler-retries'),
    );
    const listed = await invoke('workflow', { threadId: quick.id, operation: 'worktrees' });
    assert.ok(
      listed.some((w) => w.path === provisioned.cwd && w.owner === 'Scheduler retries'),
      JSON.stringify(listed),
    );
    await threadContextMenu('Scheduler retries');
    await $('.context-menu').$('button=Change workspace…').click();
    const changeWorkspace = await $('[role="dialog"][aria-label="Change workspace"]');
    await changeWorkspace.waitForDisplayed();
    await changeWorkspace.$('input[aria-label="Workspace"]').setValue(workspace);
    await changeWorkspace.$('button=Change workspace').click();
    await browser.waitUntil(async () => !(await changeWorkspace.isExisting()));
    await browser.waitUntil(
      async () => {
        const thread = (await invoke('snapshot')).threads.find((t) => t.id === quick.id);
        return thread.setup === undefined && thread.cwd === workspace;
      },
      { timeoutMsg: 'Background workspace change did not finish' },
    );
    assert.equal((await invoke('snapshot')).threads.find((t) => t.id === quick.id).cwd, workspace);
    assert.equal(await $('.title-bar h1').getText(), 'Scheduler retries');
    assert.ok(await $('.message.user .bubble').isDisplayed());
    await threadContextMenu('Scheduler retries');
    await browser.saveScreenshot('test-results/thread-menu.png');
    await $('.context-menu').$('button=Copy worktree path').click();
    await browser.waitUntil(async () => !(await $('.context-menu').isExisting()));
  });

  it('keeps its hands off the clipboard, dialogs, and focus under test', async () => {
    const direct = await browser.execute(() =>
      navigator.clipboard.writeText('leak').then(
        () => 'wrote',
        (error) => String(error.message),
      ),
    );
    assert.match(direct, /must not touch the system clipboard/);
    const recorded = await browser.execute(() => {
      const seen = window.__riverPilotClipboardViolations ?? [];
      window.__riverPilotClipboardViolations = [];
      return seen.length;
    });
    assert.equal(recorded, 1, 'the attempt was recorded for the test hooks');
    await threadContextMenu('Thread 1');
    await $('.context-menu').$('button*=Copy worktree path').click();
    const copied = await browser.execute(() => window.__riverPilotClipboard);
    assert.ok(copied && copied.includes('/'), `copies land in memory: ${copied}`);
    await assert.rejects(
      invoke('plugin:dialog|confirm', { message: 'leak?' }),
      /not allowed|not found/,
      'the dialog plugin is not loaded under test',
    );
    assert.equal(await browser.execute(() => document.hasFocus()), false);
  });

  it('marks threads unread from the context menu until explicitly read or selected', async () => {
    await create('Manual unread target');
    const target = async () =>
      (await invoke('snapshot')).threads.find((thread) => thread.title === 'Manual unread target');
    const mark = async (label) => {
      await threadContextMenu('Manual unread target');
      await $('.context-menu').$(`button=${label}`).click();
    };
    await mark('Mark as unread');
    await browser.waitUntil(async () => (await target()).unread);
    await threadButton('Manual unread target').$('.thread-indicator.unread').waitForExist();
    assert.equal(await $('.title-bar h1').getText(), 'Manual unread target');
    await mark('Mark as read');
    await browser.waitUntil(async () => !(await target()).unread);
    await mark('Mark as unread');
    await browser.waitUntil(async () => (await target()).unread);
    await create('Other unread thread');
    await reloadApp();
    assert.equal((await target()).unread, true);
    await mark('Mark as read');
    await browser.waitUntil(async () => !(await target()).unread);
    assert.equal(await $('.title-bar h1').getText(), 'Other unread thread');
    await mark('Mark as unread');
    await browser.waitUntil(async () => (await target()).unread);
    await threadButton('Manual unread target').click();
    await browser.waitUntil(async () => !(await target()).unread);
  });

  it('opens a ready-to-type new thread without waiting for Git inspection', async () => {
    await create('Quick create latency');
    const timings = [];
    for (let sample = 0; sample < 5; sample++) {
      const elapsed = await browser.executeAsync((done) => {
        const previous = document.querySelector('textarea[aria-label="Message"]');
        const start = window.performance.now();
        const observer = new window.MutationObserver(() => {
          const next = document.querySelector('textarea[aria-label="Message"]');
          if (next && next !== previous && !next.disabled) {
            observer.disconnect();
            window.clearTimeout(deadline);
            done(window.performance.now() - start);
          }
        });
        const deadline = window.setTimeout(() => {
          observer.disconnect();
          done(null);
        }, 2000);
        observer.observe(document.querySelector('.app'), { childList: true, subtree: true });
        document.querySelector('button[aria-label="New thread"]').click();
      });
      assert.notEqual(elapsed, null, 'new-thread composer did not appear within 2s');
      timings.push(elapsed);
      assert.equal(
        await browser.execute(() => document.activeElement?.getAttribute('aria-label')),
        'Message',
      );
      await message().setValue(`Draft ${sample}`);
      assert.equal(await message().getValue(), `Draft ${sample}`);
    }
    process.stdout.write(`New-thread click-to-composer milliseconds: ${JSON.stringify(timings)}\n`);
    await browser.waitUntil(
      async () => {
        const { drafts: stored } = await invoke('compose_load');
        const drafts = stored.map((draft) => draft.text);
        return [0, 1, 2, 3, 4].every((sample) => drafts.includes(`Draft ${sample}`));
      },
      { timeoutMsg: 'rapid new-thread creation lost a typed draft' },
    );
  });

  it('edits config from the settings window and persists it', async () => {
    const backend = await $('button[aria-label="Model backend"]');
    // The bar names the provider; the host requests go to is the tooltip's and the popover's.
    const named = await backend.getText();
    assert.match(named, /^(OpenAI|ChatGPT)$/, named);
    assert.match(await backend.getAttribute('title'), /Responses API → 127\.0\.0\.1:\d+/);
    await backend.click();
    const popover = $('.backend-menu');
    await popover.waitForDisplayed();
    assert.match(await popover.$('.backend-popover-url').getText(), /127\.0\.0\.1:\d+/);
    await popover.$('button=Manage providers…').click();
    await $('.settings-window').waitForDisplayed();
    assert.ok(await $('.settings-window').$('.provider-name=OpenAI').isDisplayed());
    await browser.keys('Escape');
    await $('.settings-window').waitForExist({ reverse: true });
    await menuEvent('river-pilot-open-settings');
    await $('.settings-window').waitForDisplayed();
    await browser.saveScreenshot('test-results/settings.png');
    await $('.settings-nav').$('button=Appearance').click();
    const side = (name) =>
      $('.settings-window').$('[aria-label="Thread list"]').$(`button*=${name}`);
    assert.equal(await side('Left').getAttribute('aria-checked'), 'true');
    await side('Right').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).config.layout.mirror === true);
    assert.equal(await $('.app').getAttribute('data-mirror'), 'true');
    await side('Left').click();
    await browser.waitUntil(async () => (await invoke('snapshot')).config.layout.mirror === false);
    await $('.settings-nav').$('button=General').click();
    assert.equal(await $('[aria-label="Sound"]').getValue(), 'Glass');
    await choose('Sound', '');
    await browser.waitUntil(
      async () => (await invoke('snapshot')).config.notifications.sound === '',
    );
    await choose('Sound', 'Ping');
    await browser.waitUntil(
      async () => (await invoke('snapshot')).config.notifications.sound === 'Ping',
    );
    await $('.settings-window').$('button=Agent').click();
    const styling = await $('.settings-window').$('label*=Let agents style warps and threads');
    await styling.click();
    await browser.waitUntil(async () => (await invoke('snapshot')).config.warpStyling === true);
    await styling.click();
    await browser.waitUntil(async () => (await invoke('snapshot')).config.warpStyling === false);
    await browser.keys('Escape');
    await $('.settings-window').waitForExist({ reverse: true });
  });

  it('lists detected skills from the context popover and attaches them through slash completion', async () => {
    await threadButton('Second tenant').click();
    // Queried afresh each time: the popover unmounts when it closes, and a
    // reference to the old link is not displayed on macOS.
    const skillsLink = () => $('.context-usage .context-skills');
    const skillsRow = () => $('.context-usage .context-skills-row');
    const openPopover = async () => {
      await $('.context-ring').waitForDisplayed();
      if ((await $('.context-ring').getAttribute('aria-expanded')) !== 'true')
        await $('.context-ring').click();
      await skillsLink().waitForDisplayed();
    };
    await openPopover();
    await browser.waitUntil(async () =>
      /\d+ skills · \d+ loaded/.test(await skillsRow().getText()),
    );
    const loaded = Number(/(\d+) loaded/.exec(await skillsRow().getText())[1]);
    await skillsLink().click();
    const dialog = $('dialog.skills-dialog');
    await dialog.waitForDisplayed();
    assert.equal(
      loaded,
      (await $('[aria-label="Detected skills"]').$$('li*=always')).length,
      'a new thread counts its always-on instruction files as loaded',
    );
    await browser.saveScreenshot('test-results/context-list.png');
    const instructions = await $('[aria-label="Detected skills"]').$('li*=AGENTS.md');
    assert.match(
      await instructions.getText(),
      /always/,
      'instruction files are listed as in context',
    );
    const row = await $('[aria-label="Detected skills"]').$('li*=demo-release');
    assert.match(await row.getText(), /demo-release/);
    assert.match(await row.getText(), /idle/);
    assert.match(await row.getText(), /\.agents\/skills\/demo-release\/SKILL\.md/);
    await browser.keys('Escape');
    await dialog.waitForExist({ reverse: true });
    assert.equal(
      await browser.execute(() => document.activeElement?.getAttribute('aria-label')),
      'Message',
      'closing the skills list gives the message box its focus back',
    );
    await message().setValue('Please /demo-r');
    await $('[aria-label="Skill completions"] li.active').waitForDisplayed();
    await browser.saveScreenshot('test-results/composer.png');
    assert.match(await $('[aria-label="Skill completions"] li.active').getText(), /\/demo-release/);
    await browser.keys('Tab');
    assert.equal(await message().getValue(), 'Please /demo-release ');
    await openPopover();
    await browser.waitUntil(async () => (await skillsRow().getText()).includes('1 attached'));
    await $('.context-ring').click();
    await skillsLink().waitForExist({ reverse: true });
    await message().addValue('now');
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(async () => (await threadStatus('Second tenant')).includes('idle'));
    assert.match(await $('.message.user').getText(), /\/demo-release now/);
  });
});

describe('River Pilot composer', () => {
  it('opens the attachment picker and sends selected images and files', async () => {
    await create('Composer attachments');
    await browser.execute(() => {
      const input = document.querySelector('.composer input[type="file"]');
      input.addEventListener(
        'click',
        (event) => {
          event.preventDefault();
          input.dataset.opened = 'true';
        },
        { once: true },
      );
    });
    await $('button[aria-label="Attach files"]').click();
    assert.equal(await $('.composer input[type="file"]').getAttribute('data-opened'), 'true');
    const png =
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=';
    const selectFiles = () =>
      browser.execute((png) => {
        const input = document.querySelector('.composer input[type="file"]');
        const files = new DataTransfer();
        files.items.add(
          new window.File(
            [Uint8Array.from(window.atob(png), (char) => char.charCodeAt(0))],
            'pixel.png',
            {
              type: 'image/png',
            },
          ),
        );
        files.items.add(
          new window.File(['Attachment fixture\n'], 'notes.txt', { type: 'text/plain' }),
        );
        input.files = files.files;
        input.dispatchEvent(new Event('change', { bubbles: true }));
      }, png);
    await selectFiles();
    await browser.waitUntil(async () => (await $$('.composer .tray > li')).length === 2);
    assert.equal(await $('.composer input[type="file"]').getValue(), '');
    // A picture waits as Image 1, its file's own name nowhere in the composer.
    assert.ok(!(await message().getValue()).includes('pixel.png'), await message().getValue());
    await $('[aria-label="Remove attachment Image 1"]').click();
    await browser.waitUntil(async () => (await $$('.composer .tray > li')).length === 1);
    await selectFiles();
    await browser.waitUntil(async () => (await $$('.composer .tray > li')).length === 2);
    await browser.execute(() => {
      const input = document.querySelector('.composer input[type="file"]');
      input.files = new DataTransfer().files;
      input.dispatchEvent(new Event('change', { bubbles: true }));
    });
    assert.equal((await $$('.composer .tray > li')).length, 2, 'cancel keeps existing attachments');
    assert.ok(await $('button[aria-label="Send"]').isEnabled(), 'attachments need no prompt text');
    await browser.saveScreenshot('test-results/composer-attachments.png');
    await $('button[aria-label="Send"]').click();
    await completedReplies(1);
    await browser.waitUntil(async () =>
      (await threadStatus('Composer attachments')).includes('idle'),
    );
    assert.equal((await $$('.composer .tray > li')).length, 0);
    const thread = (await invoke('snapshot')).threads.find(
      (t) => t.title === 'Composer attachments',
    );
    const exported = await invoke('workflow', { threadId: thread.id, operation: 'export' });
    const history = (await readFile(join(exported.directory, 'history.jsonl'), 'utf8'))
      .trim()
      .split('\n')
      .map((line) => JSON.parse(line));
    const user = history.find((item) => item.type === 'message' && item.role === 'user');
    const image = user.content.findIndex((part) => part.type === 'input_image');
    assert.equal(user.content[image].image_url, `data:image/png;base64,${png}`);
    // The model reads which file each name is: the sent text links it by name, and the image
    // comes after its name and path.
    const path = /^Attached image "Image 1": (.+\/attachments\/[0-9a-f]{64}\.png)$/.exec(
      user.content[image - 1].text,
    )?.[1];
    assert.ok(path, `the image has no path before it: ${JSON.stringify(user.content)}`);
    assert.ok(user.content[0].text.includes(`[Image 1](<${path}>)`), user.content[0].text);
    assert.ok(!user.content[0].text.includes('pixel.png'), user.content[0].text);
    const file = user.content.find(
      (part) => part.type === 'input_text' && part.text.startsWith('Attached file: '),
    );
    assert.equal(
      await readFile(file.text.slice('Attached file: '.length), 'utf8'),
      'Attachment fixture\n',
    );
  });
});

describe('River Pilot traces', () => {
  it('stops generating a command without executing it or leaving a busy row', async () => {
    await create('Interrupted command');
    await send('streamed command fixture');
    await browser.waitUntil(async () => {
      await openSpans();
      return $('.run-title.shimmer').isDisplayed();
    });
    await killFromShortcut('Interrupted command');
    await browser.waitUntil(async () => (await $$('.messages .shimmer')).length === 0, {
      timeoutMsg: 'a busy row kept shimmering after the kill',
    });
    await expandWorked();
    assert.equal(await $('.run-block').getAttribute('aria-busy'), 'false');
    assert.match(await $('.run-output').getText(), /ended before execution/);
    assert.ok(!(await $('button=Allow once').isExisting()));
  });
});

describe('River Pilot send after the turn', () => {
  const rows = () => $$('[aria-label="Sent after this turn"] li');
  const pressTab = () =>
    browser.execute(() => {
      document
        .querySelector('textarea[aria-label="Message"]')
        .dispatchEvent(
          new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
        );
    });
  const sendAfterTurn = async (text) => {
    await browser.waitUntil(async () => (await $$('.pending-submission')).length === 0, {
      timeoutMsg: 'The previous submission was not accepted before sending another',
    });
    const count = (await rows()).length;
    await message().setValue(text);
    await pressTab();
    await browser
      .waitUntil(
        async () =>
          (await rows()).length === count + 1 && (await $$('.pending-submission')).length === 0,
      )
      .catch(async (error) => {
        const state = await browser.execute(() => ({
          rows: [...document.querySelectorAll('[aria-label="Sent after this turn"] li')].map(
            (row) => row.textContent,
          ),
          pending: [...document.querySelectorAll('.pending-submission')].map((row) => ({
            state: row.getAttribute('data-send-state'),
            text: row.textContent,
          })),
          composer: document.querySelector('textarea[aria-label="Message"]')?.value,
          users: document.querySelectorAll('.message.user').length,
        }));
        const snapshot = await invoke('snapshot');
        throw new Error(
          `The message sent after the turn did not get its row: ${JSON.stringify({ text, count, ...state, queued: snapshot.queued, compose: (await invoke('compose_load')).pending })}`,
          { cause: error },
        );
      });
  };
  const enable = async (enabled) => {
    await invoke('act', {
      action: { action: 'set_config', patch: { sendAfterTurn: { enabled } } },
    });
  };
  const enabledInView = () =>
    browser.waitUntil(async () =>
      ((await $('button.send').getAttribute('title')) ?? '').includes('Tab'),
    );

  before(() => enable(true));
  after(() => enable(false));

  it('requires a completion reply before advancing after-turn work and pauses on repeated empty replies', async () => {
    for (const fail of [false, true]) {
      const title = fail ? 'Empty completion failure' : 'Empty completion recovery';
      await create(title);
      await enabledInView();
      await send(fail ? 'empty completion failure fixture' : 'empty completion fixture');
      await $('button=Allow once').waitForDisplayed();
      await sendAfterTurn('queued after the current task');
      await $('button=Allow once').click();
      if (!fail) await completedReplies(2);
      const expected = fail ? ['user'] : ['user', 'assistant', 'user', 'assistant'];
      const thread = () =>
        invoke('snapshot').then((snapshot) =>
          snapshot.threads.find((thread) => thread.title === title),
        );
      const messageKinds = async () =>
        (await readTranscript(invoke, (await thread()).id))
          .filter((item) => ['user', 'assistant'].includes(item.kind) && item.text.trim())
          .map((item) => item.kind);
      await browser.waitUntil(
        async () =>
          (await messageKinds()).length === expected.length &&
          (await thread()).status === (fail ? 'failed' : 'idle'),
        { timeoutMsg: `${title} did not settle after the after-turn request` },
      );
      assert.deepEqual(await messageKinds(), expected);
      await browser.waitUntil(
        async () =>
          (await threadStatus(title)).includes(fail ? 'failed' : 'idle') &&
          (await rows()).length === (fail ? 1 : 0) &&
          (fail || (await $$('.message.user')).length === 2),
        { timeoutMsg: `${title} did not render its settled rows and transcript` },
      );
      if (fail) assert.equal((await thread()).queuePaused, true);
    }
  });

  it('sends after the turn by Tab, edits a row in place, steers by Enter, and drains in order after tools finish', async () => {
    await create('Queue flow');
    await enabledInView();
    await send('queue tool fixture');
    await browser.waitUntil(async () => {
      await openSpans();
      return $('.run-block[aria-busy="true"] .run-title.shimmer').isDisplayed();
    });
    await $('.activity-line').waitForExist({
      reverse: true,
      timeoutMsg: 'active tools replace Working',
    });
    await sendAfterTurn('queued feature A');
    await sendAfterTurn('queued feature B');
    assert.equal((await $$('.message.user')).length, 1);
    await (await rows())[0].$('button=Edit').click();
    const editor = $('textarea[aria-label="Message sent after this turn"]');
    await editor.waitForDisplayed();
    assert.equal(await editor.getValue(), 'queued feature A');
    await editor.setValue('edited feature A');
    await browser.keys('Enter');
    await browser.waitUntil(async () =>
      (await (await rows())[0].getText()).includes('edited feature A'),
    );
    await $('button=Allow once').click();
    await steer('extra context for the active task');
    await browser.waitUntil(
      async () => (await $$('.message.user')).length === 2 && (await rows()).length === 2,
      { timeoutMsg: 'Steering was not acknowledged while keeping the two after-turn messages' },
    );
    await browser.saveScreenshot('test-results/queue-working.png');
    const gate = new globalThis.URL(
      '/test/gates/queue-tool',
      process.env.RIVER_PILOT_TEST_MODEL_URL,
    );
    await browser.waitUntil(
      async () => {
        const response = await fetch(gate, { signal: globalThis.AbortSignal.timeout(3000) });
        assert.equal(response.status, 200);
        return (await response.json()).waiting;
      },
      { timeoutMsg: 'the queue tool did not reach its release gate' },
    );
    const released = await fetch(gate, {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    assert.equal(released.status, 204, 'the queue tool was released after steering');
    await browser.waitUntil(
      async () => {
        const snapshot = await invoke('snapshot');
        const thread = snapshot.threads.find((thread) => thread.title === 'Queue flow');
        return (
          thread.status === 'idle' && !snapshot.queued.some((item) => item.threadId === thread.id)
        );
      },
      { timeoutMsg: 'after-turn messages did not finish after the running tool' },
    );
    await browser.waitUntil(async () => (await rows()).length === 0);
    const prompts = await $$('.message.user .user-text').map((item) => item.getText());
    assert.deepEqual(prompts, [
      'queue tool fixture',
      'extra context for the active task',
      'edited feature A',
      'queued feature B',
    ]);
    await expandWorked();
    // Opened work shows every thought.
    const emptyThought = (await $$('.reasoning-trace'))[0];
    await emptyThought.$('summary').click();
    await emptyThought.$('.reasoning-text').waitForDisplayed();
    assert.match(await emptyThought.getText(), /Reasoning hidden by provider/);
    const output = await $('.run-block').getText();
    assert.ok(output.includes('queue-tool-finished') && !output.includes('Canceled'));
  });
});

describe('River Pilot sidebar', () => {
  it('keeps workspace views clickable without default keyboard bindings', async () => {
    await create('Unbound workspace views');
    const config = (await invoke('snapshot')).config;
    for (const [label, action] of [
      ['Work Log', 'open_work_log'],
      ['Plans', 'open_plans'],
    ]) {
      assert.equal(config.keys[action], undefined);
      await openView(label);
      await browser.waitUntil(
        async () => (await $('[role="tab"][aria-selected="true"]').getText()) === label,
      );
    }
    await $('button[aria-label="Views"]').click();
    const menu = '[role="menu"][aria-label="Views"]';
    await $(menu).waitForDisplayed();
    const texts = await $$(`${menu} [role="menuitem"]`).map((item) => item.getText());
    for (const label of ['Work Log', 'Plans']) assert.ok(texts.includes(label), texts.join());
    await browser.keys('Escape');
  });

  it('extends the thread list to the bottom without footer actions', async () => {
    await $('.sidebar nav').waitForDisplayed();
    const layout = await browser.execute(() => {
      const sidebar = document.querySelector('.sidebar');
      return {
        bottom: sidebar.getBoundingClientRect().bottom,
        listBottom: sidebar.querySelector('nav').getBoundingClientRect().bottom,
        lastChild: sidebar.lastElementChild.tagName,
      };
    });
    assert.equal(layout.lastChild, 'NAV');
    assert.ok(Math.abs(layout.bottom - layout.listBottom) < 1, JSON.stringify(layout));
  });
});

describe('River Pilot retirement', () => {
  it('retains an empty thread for Undo, restoring its original identity and selection', async () => {
    await create('Empty retirement');
    await browser.waitUntil(
      async () =>
        !(await invoke('snapshot')).threads.find((t) => t.title === 'Empty retirement').setup,
    );
    const id = (await invoke('snapshot')).view.selected;
    await threadContextMenu('Empty retirement');
    await $('[role="menuitem"]=Retire').click();
    await $('.sidebar .placement-undo').waitForDisplayed();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((t) => t.id === id)?.placement === 'retired',
    );
    assert.equal(await $('.placement-confirm').isExisting(), false);
    assert.equal(await $('.messages').isExisting(), false);
    await $('.placement-undo .undo-foot button').click();
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return (
        snapshot.view.selected === id &&
        snapshot.threads.find((t) => t.id === id)?.placement === 'active'
      );
    });
    await browser.refresh();
    await threadButton('Empty retirement').waitForDisplayed();
    assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
  });

  it('refuses to retire a thread whose draft is still unsent', async () => {
    await create('Draft retirement');
    await message().setValue('Keep this unsent request');
    await threadContextMenu('Draft retirement');
    await $('[role="menuitem"]=Retire').click();
    const refusal = $('.sidebar .placement-undo p[role="status"]');
    await refusal.waitForDisplayed();
    assert.match(await refusal.getText(), /unsaved work/);
    assert.equal(await $('.placement-undo .undo-foot').isExisting(), false);
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    const thread = (await invoke('snapshot')).threads.find((t) => t.title === 'Draft retirement');
    assert.equal(thread.placement, 'active');
    assert.equal(await localDraft(thread.id), 'Keep this unsent request');
    assert.equal(await message().getValue(), 'Keep this unsent request');
  });
});

describe('River Pilot work log', () => {
  it('reviews changelog-sized outcomes by window and owner without mixing in documents', async () => {
    await create('Work log owner');
    const owner = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Work log owner',
    );
    await invoke('workflow', {
      threadId: owner.id,
      operation: 'create_plan',
      input: {
        name: 'Current plan',
        plan: '# Plan\n\nWork in progress.',
        overview: 'Plan, not a shipped outcome',
        todos: [],
      },
    });
    for (const [title, kind, state] of [
      ['Fix retry accounting when workers are replaced', 'bug', 'completed'],
      ['Identify the cause of delayed input', 'triage', 'completed'],
      ['Measure input latency after the fix', 'benchmark', 'planned'],
    ])
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'milestone',
        input: {
          title,
          kind,
          state,
          evidence: ['tests/retry.rs'],
          revision: 0,
          area: 'runtime',
        },
      });
    await create('Other work log owner');
    const other = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Other work log owner',
    );
    await invoke('workflow', {
      threadId: other.id,
      operation: 'milestone',
      input: {
        title: 'Add keyboard navigation to the work log',
        kind: 'feature',
        state: 'completed',
        evidence: ['navigation.ts'],
        revision: 0,
        area: 'UI',
      },
    });
    await threadButton('Work log owner').click();
    await openView('Work Log');
    const pane = () => $('.document-pane');
    await browser.waitUntil(async () => (await pane().$$('.work-entry')).length === 2);
    assert.equal((await pane().$$('.scope-toggle')).length, 0);
    assert.equal((await pane().$$('.work-owner=Other work log owner')).length, 0);
    assert.equal((await pane().$$('.workspace-panel:not([hidden]) .plan-preview')).length, 0);
    assert.equal((await pane().$$('.document-revisions')).length, 0);
    await pane().$('summary*=Up next').click();
    assert.match(await pane().$('.planned-result').getText(), /Measure input latency/);
    await pane().$('.work-entry summary').click();
    assert.match(await pane().$('.work-entry[open] .work-evidence').getText(), /tests\/retry.rs/);
    await browser.saveScreenshot('test-results/work-log-pane.png');
    await pane().$('button=Copy for summary').click();
    await pane().$('button=Copied').waitForDisplayed();
    await reloadApp();
    await openView('Work Log');
    await browser.waitUntil(async () => (await pane().$$('.work-entry')).length === 2);
    await threadButton('Other work log owner').click();
    await openView('Work Log');
    await browser.waitUntil(async () => (await pane().$$('.work-entry')).length === 1);
    await pane().$('summary*=Up next').click();
    assert.equal((await pane().$$('.planned-result')).length, 0);
    await menuEvent('river-pilot-all-work');
    const combined = () => $('.conversation .work-log');
    await combined().$('.work-owner=Work log owner').waitForDisplayed();
    await combined().$('.work-owner=Other work log owner').waitForDisplayed();
    assert.ok(!(await pane().isDisplayed()), 'the combined log has its own view');
    await combined().$('button=Copy for summary').waitForEnabled();
    await combined().$('button=Copy for summary').click();
    await combined().$('button=Copied').waitForDisplayed();
    await combined().$('button=Custom').click();
    for (const [label, value] of [
      ['Work log from', '2000-01-01'],
      ['Work log through', '2000-01-03'],
    ]) {
      await browser.execute(
        (label, value) => {
          const input = document.querySelector(`[aria-label="${label}"]`);
          Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(
            input,
            value,
          );
          input.dispatchEvent(new Event('input', { bubbles: true }));
        },
        label,
        value,
      );
    }
    await browser.waitUntil(async () =>
      (await combined().getText()).includes('No completed work recorded'),
    );
    assert.equal((await combined().$$('.work-entry')).length, 0);
    await combined().$('button=Today').click();
    await combined().$('.work-owner=Other work log owner').waitForDisplayed();
    await combined().$('.work-owner=Other work log owner').click();
    await browser.waitUntil(
      async () => (await pane().$('button=Today').getAttribute('aria-pressed')) === 'true',
    );
    await menuEvent('river-pilot-all-work');
    await $('.conversation .work-entry').waitForDisplayed();
    assert.ok(!(await pane().isDisplayed()), 'the wide report does not duplicate the pane');
    await browser.saveScreenshot('test-results/work-log-wide.png');
    await $('.conversation').$('.work-owner=Work log owner').click();
    await $('.composer').waitForDisplayed();
    await openView('Plans');
    await $('.plan-index').waitForDisplayed();
    assert.equal(
      await $('.workspace-panel:not([hidden]) .plan-preview').isDisplayed(),
      false,
      'Plans is an index, not a plan preview',
    );
  });

  it('lets Ask summarize work across threads without exposing their unsent drafts', async () => {
    await create('Report source');
    const source = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Report source',
    );
    await message().setValue('Private unsent draft');
    await browser.waitUntil(async () => (await localDraft(source.id)) === 'Private unsent draft');
    const result = await invoke('workflow', {
      threadId: source.id,
      operation: 'milestone',
      input: {
        title: 'Diagnose a scheduling failure',
        kind: 'investigation',
        state: 'completed',
        evidence: ['diagnosis.md'],
        revision: 0,
        area: 'scheduler',
      },
    });
    await create('Report reader');
    await send('work log report fixture');
    await $('.message.assistant:has(code) [aria-label="Fork from this message"]').waitForExist();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.title === 'Report reader')
          .status === 'idle',
    );
    assert.equal(await localDraft(source.id), 'Private unsent draft');
    const report = JSON.parse(await $('.message.assistant code').getText());
    assert.ok(report.outcomes.some((outcome) => outcome.id === result.id));
    assert.ok(report.threads.some((thread) => thread.id === source.id));
    for (const thread of report.threads)
      assert.deepEqual(Object.keys(thread).sort(), [
        'conversation',
        'cwd',
        'host',
        'id',
        'lastSeq',
        'ownHost',
        'placement',
        'title',
        'warp',
      ]);
    assert.ok(Array.isArray(report.planned));
  });
});

describe('River Pilot questions', () => {
  it('keeps an unanswered decision in the dock, with its draft, while queued requests run past it', async () => {
    await create('Question queue');
    await send('question fixture');
    await openDecision();
    const layouts = await browser.execute(() => {
      const card = document.querySelector('.decision-dock .question-card');
      const dock = card.closest('.decision-dock');
      const container = card.closest('.conversation');
      const originalWidth = container.style.width;
      const label = card.querySelector('.question-option span');
      const originalLabel = label.textContent;
      label.textContent = 'Long choice with a path: ' + '/workspace'.repeat(30);
      const box = (element) => {
        const { left, top, right, bottom, width, height } = element.getBoundingClientRect();
        return { left, top, right, bottom, width, height };
      };
      try {
        return [280, 800, 1800].map((width) => {
          container.style.width = `${width}px`;
          return {
            container: box(container),
            dock: box(dock),
            composer: box(document.querySelector('.composer')),
            choices: [...card.querySelectorAll('.question-option')].map(box),
            answer: box(card.querySelector('textarea')),
            overflow: card.scrollWidth - card.clientWidth,
          };
        });
      } finally {
        container.style.width = originalWidth;
        label.textContent = originalLabel;
      }
    });
    assert.equal(await $('.composer').isDisplayed(), true);
    for (const layout of layouts) {
      const detail = JSON.stringify(layout);
      assert.ok(Math.abs(layout.dock.width - layout.composer.width) < 1, detail);
      assert.ok(Math.abs(layout.dock.left - layout.composer.left) < 1, detail);
      assert.ok(layout.dock.bottom <= layout.composer.top + 1, detail);
      assert.ok(layout.overflow <= 1, detail);
      assert.ok(layout.answer.height <= 40, detail);
      for (let index = 1; index < layout.choices.length; index++) {
        assert.ok(layout.choices[index].top >= layout.choices[index - 1].bottom, detail);
        assert.ok(Math.abs(layout.choices[index].left - layout.choices[0].left) < 1, detail);
      }
    }
    const id = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Question queue',
    ).id;
    await $('[aria-label="Your answer"]').setValue('Keep the findings; do not change source.');
    await $$('.decision-dock .question-option')[1].click();
    for (let index = 0; index < 5; index++) {
      await invoke('act', {
        action: {
          action: 'send',
          id,
          prompt: `Queued feature ${index}`,
          skills: [],
          attachments: [],
          delivery: 'queue',
        },
      });
    }
    await browser.waitUntil(async () => {
      const snapshot = await invoke('snapshot');
      return (
        snapshot.threads.find((thread) => thread.id === id).status === 'idle' &&
        !snapshot.queued.some((message) => message.threadId === id)
      );
    });
    assert.equal(
      (await readTranscript(invoke, id)).filter((item) => item.kind === 'user').length,
      6,
    );
    await reloadApp();
    await openDecision();
    assert.equal(
      await $$('.decision-dock .question-option')[1].getAttribute('aria-pressed'),
      'true',
    );
    assert.equal(
      await $('[aria-label="Your answer"]').getValue(),
      'Keep the findings; do not change source.',
    );
    await $$('.decision-dock .question-option')[1].click();
    assert.equal(
      await $$('.decision-dock .question-option')[1].getAttribute('aria-pressed'),
      'false',
    );
    await browser.keys('b');
    assert.equal(
      await $$('.decision-dock .question-option')[1].getAttribute('aria-pressed'),
      'true',
    );
    await browser.keys('Enter');
    await $('.decision-dock').waitForExist({ reverse: true });
    const question = await browser.waitUntil(async () => {
      const items = await readTranscript(invoke, id);
      const asked = items.find((item) => item.kind === 'question');
      return (
        asked.state === 'resolved' &&
        items.some((item) => item.kind === 'user' && item.answerTo === asked.id) &&
        asked
      );
    });
    assert.deepEqual(question.request.questions[0].answer.selected, ['Keep investigation only']);
    assert.equal(
      question.request.questions[0].answer.text,
      'Keep the findings; do not change source.',
    );
    assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
  });

  it('preserves an unanswered question through Stop and accepts a free-text answer', async () => {
    await create('Stopped question');
    await send('question fixture');
    await openDecision();
    const id = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Stopped question',
    ).id;
    await invoke('act', { action: { action: 'stop', id } });
    await reloadApp();
    await openDecision();
    await $('[aria-label="Your answer"]').setValue(
      'Discuss a different approach before making changes.',
    );
    await $('.decision-dock .question-card button[type="submit"]').click();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === id).status === 'idle',
    );
    const question = (await readTranscript(invoke, id)).find((item) => item.kind === 'question');
    assert.equal(
      question.request.questions[0].answer.text,
      'Discuss a different approach before making changes.',
    );
    assert.ok(!(await $('[aria-label="Reported error"]').isExisting()));
  });
});

describe('River Pilot plans', () => {
  it('keeps text entered while a plan save is in flight', async () => {
    await create('Slow plan save');
    const owner = (await invoke('snapshot')).threads.find((t) => t.title === 'Slow plan save');
    await invoke('workflow', {
      threadId: owner.id,
      operation: 'create_plan',
      input: { name: 'Save race', overview: 'Retain edits', plan: '# Initial plan', todos: [] },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    await documentView('Editor');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue('# First edit');
    const lock = spawn(
      'python3',
      [
        '-u',
        '-c',
        `
import sqlite3, sys, select
conn = sqlite3.connect(sys.argv[1], timeout=2)
conn.execute('BEGIN IMMEDIATE')
print('locked', flush=True)
select.select([sys.stdin], [], [], 4)
conn.commit()
conn.close()
`,
        join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'),
      ],
      { stdio: ['pipe', 'pipe', 'inherit'] },
    );
    try {
      const [ready] = await once(lock.stdout, 'data', {
        signal: globalThis.AbortSignal.timeout(3000),
      });
      assert.match(ready.toString(), /locked/);
      await $('.editor-tab.active .close-tab.dirty').waitForExist();
      await editorKey('s');
      assert.equal(await tabActionEnabled('Discard changes'), false, 'the save is in flight');
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
        '# Second edit while saving',
      );
    } finally {
      lock.stdin.end();
      if (lock.exitCode === null)
        await once(lock, 'exit', { signal: globalThis.AbortSignal.timeout(5000) });
    }
    await browser.waitUntil(async () => await tabActionEnabled('Discard changes'));
    assert.match(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').getText(),
      /Second edit while saving/,
    );
    await saveEditor();
    await documentView('Preview');
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) .plan-preview').getText(),
      /Second edit while saving/,
    );
    await reloadApp();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) .plan-preview').getText(),
      /Second edit while saving/,
    );
  });

  it('opens View plan as rendered Markdown with visible preview and editor controls', async () => {
    await create('Rendered plan view');
    await send('record fixture');
    await $('.created-plan').waitForDisplayed();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    await openView('Work Log');
    assert.equal(await $('button.document-view-toggle').isExisting(), false);
    assert.equal(await $('.plan-build').isExisting(), false);
    await $('.created-plan button').click();
    const preview = $('.workspace-panel:not([hidden]) .plan-preview');
    await preview.$('h1').waitForDisplayed();
    assert.equal(await preview.$('h1').getText(), 'Agent plan');
    assert.equal(await $('.workspace-panel:not([hidden]) .cm-editor').isExisting(), false);
    const toggle = $('button.document-view-toggle');
    assert.equal(await toggle.getText(), 'Editor');
    assert.equal(await toggle.isEnabled(), true);
    await toggle.click();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    assert.equal(await toggle.getText(), 'Preview');
    await toggle.click();
    await preview.$('h1').waitForDisplayed();
    assert.equal((await $$('.message.user')).length, 1, 'view changes do not start Build');
    await reloadApp();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.equal(await $('button.document-view-toggle').getText(), 'Editor');
    const owner = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Rendered plan view',
    );
    const plan = (
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'details',
        input: { view: 'full' },
      })
    ).artifacts.find((artifact) => artifact.kind === 'plan');
    await browser.waitUntil(async () => $('.document-view-actions .plan-build').isEnabled());
    await $('.document-view-actions .plan-build').click();
    await browser.waitUntil(async () => (await $$('.message.user')).length === 2);
    const builtId = await (await $$('.message.user')).at(-1).getAttribute('data-item-id');
    const built = (selector) =>
      $(`.message.user:not(.pending-submission)[data-item-id="${builtId}"] ${selector}`);
    await browser.waitUntil(
      async () => (await built('.show-more').isExisting()) || built('.user-text h1').isDisplayed(),
    );
    if (await built('.show-more').isExisting()) await built('.show-more').click();
    await browser.waitUntil(() => built('.user-text h1').isDisplayed(), {
      timeoutMsg: 'the built plan remains rendered Markdown',
    });
    const request = await built('.user-text').getText();
    assert.match(request, new RegExp(`reviewed revision ${plan.revision}`));
    await browser.waitUntil(async () =>
      (await threadStatus('Rendered plan view')).includes('idle'),
    );
  });

  it('reviews, edits, recovers, and builds the exact plan without losing concurrent changes', async () => {
    await create('Plan review');
    await send('record fixture');
    await browser.waitUntil(async () => (await threadStatus('Plan review')).includes('idle'));
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    assert.ok((await $('[role="tab"][aria-selected="true"]').getText()).length > 0);
    assert.equal((await $$('.message.user')).length, 1, 'creating a plan must not start Build');
    assert.equal((await $$('.plan-task')).length, 1);
    const owner = (await invoke('snapshot')).threads.find((t) => t.title === 'Plan review');
    const original = (
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'details',
        input: { view: 'full' },
      })
    ).artifacts[0];
    await $('.created-plan').waitForDisplayed();
    assert.equal(
      await browser.execute(
        () => document.querySelector('.created-plan').closest('.work-block') === null,
      ),
      true,
    );
    await invoke('workflow', {
      threadId: owner.id,
      operation: 'create_plan',
      input: {
        name: 'Another plan',
        overview: 'Different document',
        plan: '# Another plan',
        todos: [],
      },
    });
    await $('button[aria-label="Hide right pane"]').click();
    await reloadApp();
    await $('.created-plan button').click();
    await browser.waitUntil(async () =>
      $('[role="tabpanel"]:not([hidden]) .plan-preview').isDisplayed(),
    );
    await browser.waitUntil(() =>
      browser.execute(
        (threadId, artifactId) => {
          const location = JSON.parse(window.sessionStorage.getItem('river-pilot-navigation'))
            .current.location;
          return (
            location.thread === threadId &&
            location.document?.kind === 'plan' &&
            location.document.threadId === threadId &&
            location.document.artifactId === artifactId
          );
        },
        owner.id,
        original.id,
      ),
    );
    assert.equal(await $('.editor-tab.active [role="tab"]').getText(), original.title);
    assert.equal((await $$('.message.user')).length, 1, 'View plan does not start Build');
    const taskLayout = await browser.execute(() => {
      const body = document.querySelector('.workspace-panel:not([hidden]) .plan-preview');
      const markdown = body.querySelector('.markdown');
      const spacer = document.createElement('div');
      spacer.style.height = '1600px';
      markdown.append(spacer);
      const tasks = document.querySelector('.plan-tasks');
      const before = tasks.getBoundingClientRect().top;
      body.scrollTop = 100;
      const after = tasks.getBoundingClientRect().top;
      const result = {
        inDocument: body.contains(tasks),
        belowText: tasks.getBoundingClientRect().top >= markdown.getBoundingClientRect().bottom,
        movement: before - after,
        ownScroll: tasks.scrollHeight - tasks.clientHeight,
      };
      spacer.remove();
      body.scrollTop = 0;
      return result;
    });
    assert.equal(taskLayout.inDocument, true);
    assert.equal(taskLayout.belowText, true);
    assert.ok(Math.abs(taskLayout.movement - 100) < 1, JSON.stringify(taskLayout));
    assert.ok(taskLayout.ownScroll <= 1, JSON.stringify(taskLayout));
    await documentView('Editor');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
      '# Reviewed plan\n\nKeep my local edits.',
    );
    await create('Plan draft neighbor');
    await threadButton('Plan review').click();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').getText(),
      /Keep my local edits/,
    );
    await reloadApp();
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').getText(),
      /Keep my local edits/,
    );
    await invoke('workflow', {
      threadId: owner.id,
      operation: 'update_plan',
      input: {
        id: original.id,
        revision: original.revision,
        plan: '# Agent revision\n\nConcurrent update.',
      },
    });
    await $('.plan-warning').waitForDisplayed();
    await editorKey('s');
    assert.equal(await $('.editor-tab.active .close-tab.dirty').isExisting(), true);
    assert.match(
      (
        await invoke('workflow', {
          threadId: owner.id,
          operation: 'details',
          input: { view: 'full' },
        })
      ).artifacts.find((plan) => plan.id === original.id).text,
      /Concurrent update/,
      'a conflicting draft must not overwrite the concurrent revision',
    );
    assert.match(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').getText(),
      /Keep my local edits/,
    );
    await tabAction('Discard changes');
    await documentView('Preview');
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) .plan-preview').getText(),
      /Concurrent update/,
    );
    await documentView('Editor');
    await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').setValue(
      '# Reviewed plan\n\nBuild this reviewed version.',
    );
    await saveEditor();
    await documentView('Preview');
    await $('.plan-task input[type="checkbox"]').click();
    await browser.waitUntil(async () =>
      (await $('.plan-task').getAttribute('class')).includes('completed'),
    );
    const reviewed = (
      await invoke('workflow', {
        threadId: owner.id,
        operation: 'details',
        input: { view: 'full' },
      })
    ).artifacts.find((plan) => plan.id === original.id);
    assert.equal(reviewed.todos[0].status, 'completed');
    await tabAction('Build plan');
    await browser.waitUntil(async () => (await $$('.message.user')).length === 2);
    const builtBubble = (await $$('.message.user .user-text')).at(-1);
    const sent = await builtBubble.getText();
    assert.match(sent, /Build this reviewed version/);
    assert.match(sent, new RegExp(`reviewed revision ${reviewed.revision}`));
    assert.equal(await builtBubble.$('.plan-tasks').isExisting(), true);
    assert.equal(
      await builtBubble.$('.markdown-code-block pre code.language-json').isExisting(),
      false,
    );
    assert.equal(
      await builtBubble.$('.plan-task.completed input[type="checkbox"]').isSelected(),
      true,
    );
    await browser.waitUntil(async () => (await threadStatus('Plan review')).includes('idle'));
    await reloadApp();
    await $('.workspace-panel:not([hidden]) .plan-preview h1').waitForDisplayed();
    assert.match(
      await $('.workspace-panel:not([hidden]) .plan-preview').getText(),
      /Build this reviewed version/,
    );
    assert.equal(
      await $('.workspace-panel:not([hidden]) [aria-label="Plan Markdown"]').isExisting(),
      false,
    );
  });
});

describe('River Pilot warps', () => {
  const block = (name) => $(`section.warp[aria-label="Warp ${name}"]`);
  const createWarp = async (name) => {
    await $('button=Create warp…').click();
    await $('.warp-dialog input:not([type="radio"])').setValue(name);
    await $('.warp-dialog button[type="submit"]').click();
    await $('.warp-dialog').waitForExist({ reverse: true });
  };
  const members = (name) =>
    browser.execute(
      (name) =>
        [
          ...document.querySelectorAll(
            `section.warp[aria-label="Warp ${name}"] .thread-label strong`,
          ),
        ].map((title) => title.textContent),
      name,
    );

  it('groups threads into a warp that its threads can spawn into, message, and wait on', async () => {
    await create('Warp lead');
    await create('Warp loose');
    await threadContextMenu('Warp lead');
    await createWarp('Warp lead');
    await block('Warp lead').waitForExist();
    const created = (await invoke('snapshot')).threads.find((t) => t.title === 'Warp lead').warp;
    await invoke('act', { action: { action: 'update_warp', warp: created, name: 'Build warp' } });
    await block('Build warp').waitForExist();

    const loose = (await invoke('snapshot')).threads.find((t) => t.title === 'Warp loose');
    const leadWarp = (await invoke('snapshot')).threads.find((t) => t.title === 'Warp lead').warp;
    await invoke('act', { action: { action: 'assign_warp', id: loose.id, warp: leadWarp } });
    await browser.waitUntil(async () => (await members('Build warp')).length === 2);
    assert.deepEqual(await members('Build warp'), ['Warp lead', 'Warp loose']);

    const before = new Set((await invoke('snapshot')).threads.map((t) => t.id));
    await $('button.new-thread').click();
    let fresh;
    await browser.waitUntil(async () => {
      fresh = (await invoke('snapshot')).threads.find((t) => !before.has(t.id));
      return fresh;
    });
    assert.equal(fresh.warp, null, 'a quick new thread starts outside every warp');
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === fresh.title, {
      timeoutMsg: 'The quick thread was created but never opened',
    });
    assert.equal(
      await $('.title-bar .title-warp').isExisting(),
      false,
      'a thread outside every warp shows its title alone',
    );

    await threadButton('Warp lead').click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Warp lead');
    assert.equal(
      await $('.title-bar .title-warp').getText(),
      'Build warp',
      'the title bar names the open thread’s warp ahead of its title',
    );
    const warpName = await browser.execute(() => {
      const name = document.querySelector('.title-bar .title-warp');
      return { shown: name.clientWidth, whole: name.scrollWidth };
    });
    assert.ok(
      warpName.whole <= warpName.shown,
      `the title bar has room for the warp’s name, so none of it is cut off: ${JSON.stringify(warpName)}`,
    );
    // The setting takes the name away and brings it back without a reload.
    for (const warpName of [false, true]) {
      await invoke('act', { action: { action: 'set_config', patch: { titleBar: { warpName } } } });
      await browser.waitUntil(
        async () => (await $('.title-bar .title-warp').isExisting()) === warpName,
        { timeoutMsg: `the title bar never ${warpName ? 'named' : 'dropped'} the warp` },
      );
      assert.equal(await $('.title-bar h1').getText(), 'Warp lead');
    }
    await send('warp lead fixture');
    await browser.waitUntil(
      async () => (await $('.conversation').getText()).includes('Helper settled: true'),
      { timeout: 30000, timeoutMsg: 'The lead never heard back from the thread it spawned' },
    );
    const snapshot = await invoke('snapshot');
    const lead = snapshot.threads.find((t) => t.title === 'Warp lead');
    const helper = snapshot.threads.find((t) => t.title === 'Warp helper');
    assert.equal(helper.warp, lead.warp);
    assert.equal(helper.cwd, lead.cwd, 'a spawned thread shares the caller’s worktree by default');
    assert.equal(helper.parent, lead.id, 'a spawned thread nests under the thread that spawned it');
    assert.equal(helper.delegation, 'finished', 'the lead accepts its child before ending');
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.find((thread) => thread.id === lead.id)?.status ===
        'idle',
    );
    assert.deepEqual(await members('Build warp'), ['Warp lead', 'Warp loose']);
    await threadContextMenu('Warp lead');
    await $('button=Subthread history…').click();
    await $('.subagent-history').$('button*=Warp helper').click();
    await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === 'Warp helper');
    await browser.waitUntil(async () => (await members('Build warp')).length === 3);
    assert.deepEqual(await members('Build warp'), ['Warp lead', 'Warp helper', 'Warp loose']);
    await browser.saveScreenshot('test-results/warp-sidebar.png');

    // The lead's requests fold into spans and the replies to it stay in view.
    await browser.waitUntil(async () => (await $$('.message.peer.peer-reply')).length === 2);
    await browser.waitUntil(async () => {
      await openSpans();
      return (await $$('.message.peer.peer-request')).length === 2;
    });
    for (const chip of await $$('.message.peer .message-from .message-reference'))
      assert.equal(await chip.getText(), 'Warp lead');
    assert.match(
      await (await $$('.message.peer.peer-request .tool-subject')).at(-1).getText(),
      /warp note fixture/,
    );

    await reloadApp();
    await block('Build warp').waitForExist();
    assert.deepEqual(await members('Build warp'), ['Warp lead', 'Warp helper', 'Warp loose']);

    await contextMenu('section.warp[aria-label="Warp Build warp"] .warp-header');
    await $('button=Dissolve').click();
    await block('Build warp').waitForExist({ reverse: true });
    assert.ok((await invoke('snapshot')).threads.every((t) => t.warp === null));
  });

  it('renames and dissolves a warp through its context menu', async () => {
    await create('Menu naming');
    await threadContextMenu('Menu naming');
    await createWarp('Menu naming');
    await block('Menu naming').waitForExist();
    const thread = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Menu naming',
    );
    const group = `.warp[data-warp="${thread.warp}"]`;
    await contextMenu(`${group} .warp-header`);
    await $('button=Edit warp…').click();
    await $('.warp-dialog').waitForDisplayed();
    await $('.warp-dialog input:not([type="radio"])').setValue('Renamed group');
    await $('.warp-dialog button[type="submit"]').click();
    await $('.warp-dialog').waitForExist({ reverse: true });
    await browser.waitUntil(
      async () => (await $(group).$('.warp-name').getText()) === 'Renamed group',
    );
    assert.equal(
      (await invoke('snapshot')).warps.find((warp) => warp.id === thread.warp).name,
      'Renamed group',
    );
    await contextMenu(`${group} .warp-header`);
    await $('button=Dissolve').click();
    await $(group).waitForExist({ reverse: true });
    assert.equal(
      (await invoke('snapshot')).threads.find((item) => item.id === thread.id).warp,
      null,
    );
    await threadButton('Menu naming').waitForDisplayed();
  });

  it('opens no rename from a double-click on a folding warp name', async () => {
    await create('Name fold');
    await threadContextMenu('Name fold');
    await createWarp('Name fold');
    await block('Name fold').waitForExist();
    const thread = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Name fold',
    );
    const group = `.warp[data-warp="${thread.warp}"]`;
    const doubleClick = (selector) =>
      browser.execute((selector) => {
        document
          .querySelector(selector)
          .dispatchEvent(new MouseEvent('dblclick', { bubbles: true, detail: 2 }));
      }, selector);
    await doubleClick(`${group} .warp-name`);
    assert.equal(await $('[aria-label="Warp name"]').isExisting(), false);
    await doubleClick(`${group} .warp-header`);
    await $('[aria-label="Warp name"]').waitForDisplayed();
    await browser.keys('Escape');
    await $('[aria-label="Warp name"]').waitForExist({ reverse: true });
    await invoke('act', { action: { action: 'assign_warp', id: thread.id, warp: null } });
    await $(group).waitForExist({ reverse: true });
  });

  it('creates blank threads at the end of a warp from its plus button', async () => {
    await create('Plus lead');
    await threadContextMenu('Plus lead');
    await createWarp('Plus lead');
    await block('Plus lead').waitForExist();
    const initial = await invoke('snapshot');
    const lead = initial.threads.find((t) => t.title === 'Plus lead');
    await create('Plus elsewhere');
    const elsewhere = (await invoke('snapshot')).threads.find((t) => t.title === 'Plus elsewhere');
    await invoke('act', {
      action: {
        action: 'set_model',
        id: elsewhere.id,
        model: 'different-model',
        effort: 'low',
        window: 0,
      },
    });
    const group = () => $(`.warp[data-warp="${lead.warp}"]`);
    await group().$('.warp-add').click();
    await browser.waitUntil(
      async () =>
        (await invoke('snapshot')).threads.filter((t) => t.warp === lead.warp).length === 2,
    );
    const after = await invoke('snapshot');
    const members = after.threads.filter((t) => t.warp === lead.warp);
    assert.equal(members.length, 2);
    assert.equal(members[0].id, lead.id);
    const added = members[1];
    assert.equal(added.cwd, lead.cwd);
    assert.notEqual(added.model, 'different-model');
    assert.equal(added.model, lead.model || initial.config.defaultModel);
    assert.equal(added.effort, lead.effort || initial.config.defaultEffort);
    assert.equal(added.untitled, true);
    assert.equal(added.status, 'idle');
    assert.equal((await readTranscript(invoke, added.id)).length, 0);
    assert.equal(
      await $(`[data-thread="${added.id}"] .thread-select`).getAttribute('aria-current'),
      'page',
    );
    assert.equal(await message().getValue(), '');
    assert.equal(await $('[aria-label="Warp name"]').isExisting(), false);
    for (const member of members)
      await invoke('act', { action: { action: 'assign_warp', id: member.id, warp: null } });
    await group().waitForExist({ reverse: true });
  });
});

describe('River Pilot editor workspace', () => {
  async function createWithEditorOpen(title) {
    await create(title);
    const show = $('button[aria-label="Show right pane"]');
    if (await show.isExisting()) await show.click();
  }

  it('starts empty, keeps indexes separate, and restores closable tabs', async () => {
    await createWithEditorOpen('Editor tabs');
    await $('[aria-label="Empty editor"]').waitForDisplayed();
    assert.equal((await $$('[data-tab] [role="tab"]')).length, 0);
    await browser.saveScreenshot('test-results/editor-empty.png');
    const owner = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Editor tabs',
    );
    await openView('Plans');
    await $('[aria-label="Plans list"]').waitForDisplayed();
    const plan = await invoke('workflow', {
      threadId: owner.id,
      operation: 'create_plan',
      input: {
        name: 'Tabbed plan',
        overview: 'Review in its own editor',
        plan: '# Tabbed plan\n\nKeep the index open.',
        todos: [],
      },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    assert.equal((await $$('[data-tab] [role="tab"]')).length, 2);
    await openView('Plans');
    assert.equal(await $('.workspace-panel:not([hidden]) .plan-preview').isDisplayed(), false);
    await $('.plan-file-title').click();
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    assert.equal((await $$('[data-tab] [role="tab"]')).length, 2);
    await openView('Work Log');
    await openView('Status board');
    assert.equal((await $$('[data-tab] [role="tab"]')).length, 4);
    await $('[role="tab"]=Tabbed plan').click();
    await reloadApp();
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    assert.equal((await $$('[data-tab] [role="tab"]')).length, 4);
    await browser.saveScreenshot('test-results/editor-tabs.png');
    await $('[aria-label="Close Tabbed plan"]').click();
    await invoke('act', {
      action: { action: 'open_document', id: owner.id, document: `artifact:${plan.id}` },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    assert.equal(
      (await $$('[data-tab] [role="tab"]')).length,
      4,
      'an explicit request reopens a closed plan',
    );
    for (const button of await $$('.close-tab')) await button.click();
    await $('[aria-label="Empty editor"]').waitForDisplayed();
    await reloadApp();
    await $('[aria-label="Empty editor"]').waitForDisplayed();
  });

  it('edits, saves, reloads clean files, and preserves drafts through conflicts and thread switches', async () => {
    await create('File editing');
    const owner = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'File editing',
    );
    const path = join(workspace, 'editor.ts');
    await writeFile(path, 'function value() {\n    return 1;\n}\n');
    await invoke('act', { action: { action: 'open_document', id: owner.id, document: path } });
    const content = () => $('.workspace-panel:not([hidden]) [aria-label="File contents"]');
    await content().waitForDisplayed();
    await content().setValue('const value = 2;');
    await saveEditor();
    await browser.waitUntil(async () => (await readFile(path, 'utf8')).includes('value = 2'));
    await browser.waitUntil(async () => !(await $('[aria-label="Unsaved changes"]').isExisting()));
    await writeFile(path, 'const value = 3;\n');
    await browser.waitUntil(async () => (await content().getText()).includes('value = 3'));
    await content().setValue('const mine = 4;');
    await writeFile(path, 'const disk = 5;\n');
    await $('.file-conflict').waitForDisplayed();
    assert.match(await content().getText(), /mine = 4/);
    await createWithEditorOpen('File neighbor');
    await $('[aria-label="Empty editor"]').waitForDisplayed();
    await threadButton('File editing').click();
    await content().waitForDisplayed();
    assert.match(await content().getText(), /mine = 4/);
    await reloadApp();
    await $('.file-conflict').waitForDisplayed();
    assert.match(await content().getText(), /mine = 4/);
    await $('.file-conflict').$('button=Overwrite').click();
    await browser.waitUntil(async () => (await readFile(path, 'utf8')).includes('mine = 4'));
    await browser.waitUntil(async () => !(await $('.file-conflict').isExisting()));
    await content().setValue('const discarded = 6;');
    await writeFile(path, 'const newest = 7;\n');
    await $('.file-conflict').waitForDisplayed();
    await $('.file-conflict').$('button=Reload').click();
    await browser.waitUntil(async () => (await content().getText()).includes('newest = 7'));
    await editorKey('f');
    await $('.cm-search').waitForDisplayed();
    await browser.saveScreenshot('test-results/file-editor.png');
    await content().setValue('const recovered = 8;');
    await $('[aria-label="Close editor.ts"]').click();
    await $('[aria-label="Empty editor"]').waitForDisplayed();
    await invoke('act', { action: { action: 'open_document', id: owner.id, document: path } });
    await content().waitForDisplayed();
    assert.match(await content().getText(), /recovered = 8/);
    await content().click();
    await browser.keys(['Meta', 's']);
    await browser.waitUntil(async () => (await readFile(path, 'utf8')).includes('recovered = 8'));
  });
});

describe('River Pilot workspace grouping', () => {
  it('lists plans and work by warp and opens another thread’s plan in its own tab', async () => {
    await create('Grouped owner');
    const owner = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Grouped owner',
    );
    await invoke('act', {
      action: { action: 'create_warp', name: 'Editor group', threads: [owner.id] },
    });
    await create('Ungrouped owner');
    const other = (await invoke('snapshot')).threads.find(
      (thread) => thread.title === 'Ungrouped owner',
    );
    for (const [thread, name] of [
      [owner, 'Grouped plan'],
      [other, 'Ungrouped plan'],
    ]) {
      await invoke('workflow', {
        threadId: thread.id,
        operation: 'create_plan',
        input: {
          name,
          overview: 'Plan grouping',
          plan: `# ${name}`,
          todos: [],
        },
      });
      await invoke('workflow', {
        threadId: thread.id,
        operation: 'milestone',
        input: {
          title: `${name} outcome`,
          kind: 'feature',
          state: 'completed',
          evidence: ['src/editor.ts'],
          area: 'editor',
          revision: 0,
        },
      });
    }
    await threadButton('Grouped owner').click();
    await openView('Plans');
    await browser.waitUntil(async () => (await $$('.plan-file-title')).length === 1);
    await $('.plan-index input[type="checkbox"]').click();
    assert.equal(await $('.plan-index .warp-tag[title="Editor group"]').getText(), 'Editor group');
    await $('.plan-index [title="No warp"]').waitForDisplayed();
    await $('.plan-index tr[aria-label="Ungrouped plan"] [data-column="title"]').click();
    await browser.waitUntil(
      async () => (await $('.editor-tab.active [role=tab]').getText()) === 'Ungrouped plan',
    );
    assert.equal(
      await $('.title-bar h1').getText(),
      'Grouped owner',
      'opening another plan keeps the current chat',
    );
    await openView('Work Log');
    const work = () => $('.workspace-panel:not([hidden]) .work-log');
    await browser.waitUntil(async () => (await work().$$('.work-entry')).length === 1);
    await work().$('input[type="checkbox"]').click();
    // Every thread's results of the day are listed, so find these two by title.
    const entry = (title) => work().$(`.work-entry*=${title}`);
    await entry('Ungrouped plan outcome').waitForDisplayed();
    assert.equal(
      (await work().$$('.work-entry')).length,
      (await work().$$('.work-day .work-entry')).length,
      'every result sits under a day',
    );
    assert.equal((await work().$$('.work-results .work-warp')).length, 0);
    const named = entry('Grouped plan outcome').$('.work-entry-owner');
    assert.deepEqual(
      [await named.$('.work-owner').getText(), await named.$('span').getText()],
      ['Grouped owner', 'Editor group'],
      'a result names its thread and warp',
    );
    const unwarped = await entry('Ungrouped plan outcome').getText();
    assert.ok(unwarped.includes('Ungrouped owner'), unwarped);
    assert.ok(!unwarped.includes('Editor group'), unwarped);
    await browser.saveScreenshot('test-results/workspace-grouping.png');
  });
});
