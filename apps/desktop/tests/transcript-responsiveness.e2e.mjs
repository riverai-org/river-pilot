import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { forgetHostRows, hostRows } from './host-rows.mjs';
import { seedLongTranscript } from './transcript-fixture.mjs';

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

async function count(selector) {
  return browser.execute((selector) => document.querySelectorAll(selector).length, selector);
}

async function fold(open) {
  await browser.execute((open) => {
    for (const block of document.querySelectorAll('.messages .work-block')) {
      block.open = open;
      block.dispatchEvent(new Event('toggle'));
    }
  }, open);
  await browser.executeAsync((done) =>
    window.requestAnimationFrame(() => window.requestAnimationFrame(done)),
  );
}

describe('Large transcript responsiveness', () => {
  it('keeps the reading position and accepts input as one large reply grows', async () => {
    await $('.status-bar').waitForExist();
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Growing reply', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${threadId}"] .thread-select`).click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const item = {
      threadId,
      id: 'growing',
      seq: 1,
      kind: 'assistant',
      state: 'running',
      rev: 1,
      text: '*Paragraph.*\n\n'.repeat(2040),
    };
    await invoke('plugin:event|emit', { event: 'river-pilot-live', payload: { threadId, item } });
    await $('#message-growing em').waitForExist();
    await browser.waitUntil(() =>
      browser.execute(() => {
        const viewport = document.querySelector('.messages');
        return viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop < 2;
      }),
    );
    const anchor = await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop -= 1500;
      viewport.dispatchEvent(new Event('scroll'));
      return viewport.scrollTop;
    });
    await $('[aria-label="Scroll to latest"]').waitForExist();
    const input = await $('[aria-label="Message"]');
    for (let i = 0; i < 4; i++) {
      item.text += `**Update ${i}**\n\n`.repeat(4);
      item.rev++;
      await invoke('plugin:event|emit', { event: 'river-pilot-live', payload: { threadId, item } });
      await input.addValue('a');
      await browser.waitUntil(async () => (await count('#message-growing strong')) === (i + 1) * 4);
    }
    try {
      await invoke(
        'plugin:event|emit',
        hostRows({
          threadId,
          item: { ...item, state: 'complete', rev: item.rev + 1, text: item.text + '## Finished' },
        }),
      );
      await $('#message-growing h2').waitForExist();
      assert.equal(await count('#message-growing em'), 2040);
      assert.equal(await count('#message-growing strong'), 16);
      assert.equal(await input.getValue(), 'aaaa');
      const scroll = await browser.execute(() => document.querySelector('.messages').scrollTop);
      assert.ok(Math.abs(scroll - anchor) < 2, JSON.stringify({ scroll, anchor }));
    } finally {
      await invoke('plugin:event|emit', forgetHostRows);
    }
  });

  it('releases folded content and avoids transcript mutations while typing', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: {
        title: 'Large transcript typing',
        cwd: process.env.RIVER_PILOT_TEST_WORKSPACE,
      },
    });
    seedLongTranscript(id);
    await seedThreadOnReload(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    for (let page = 0; page < 9; page++) {
      const previous = await count('.messages .message.user');
      await browser.execute(() => {
        const viewport = document.querySelector('.messages');
        viewport.scrollTop = Math.min(300, viewport.clientHeight / 2);
        viewport.dispatchEvent(new Event('scroll'));
      });
      await browser.waitUntil(async () => (await count('.messages .message.user')) > previous);
    }
    const foldedNodes = await count('.messages *');
    await fold(true);
    // An opened span reads its events, so it is expanded once none still says it is loading;
    // a read landing later would be counted below as typing's mutations.
    await browser.waitUntil(
      async () =>
        (await count('.messages .work-content')) > 0 &&
        (await count('.messages .work-content > [role="status"]')) === 0,
      { timeout: 30_000, timeoutMsg: 'the opened spans never finished reading their events' },
    );
    const expandedNodes = await count('.messages *');
    await fold(false);
    const collapsedNodes = await count('.messages *');
    await $('[aria-label="Message"]').click();
    const samples = await browser.executeAsync((done) => {
      const input = document.querySelector('[aria-label="Message"]');
      const set = Object.getOwnPropertyDescriptor(
        window.HTMLTextAreaElement.prototype,
        'value',
      ).set;
      const samples = [];
      let mutations = 0;
      const observer = new window.MutationObserver((records) => {
        mutations += records.length;
      });
      observer.observe(document.querySelector('.messages-content'), {
        subtree: true,
        childList: true,
        characterData: true,
      });
      function type() {
        const start = window.performance.now();
        set.call(input, `${input.value}a`);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        const handlerMs = window.performance.now() - start;
        window.requestAnimationFrame(() => {
          samples.push({ handlerMs, frameMs: window.performance.now() - start });
          if (samples.length < 30) type();
          else {
            observer.disconnect();
            done({ samples, mutations, characters: input.value.length });
          }
        });
      }
      type();
    });
    process.stdout.write(
      `Transcript responsiveness: ${JSON.stringify({ foldedNodes, expandedNodes, collapsedNodes, ...samples })}\n`,
    );
    assert.equal(samples.characters, 30);
    assert.equal(await count('.messages .work-content'), 0);
    assert.equal(collapsedNodes, foldedNodes);
    assert.equal(samples.mutations, 0, 'Typing must not rebuild transcript DOM');
    const beforeScroll = await count('.messages .message.user');
    const anchor = await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = viewport.scrollHeight;
      viewport.dispatchEvent(new Event('scroll'));
      viewport.scrollTop = Math.min(300, viewport.clientHeight / 2);
      const top = viewport.getBoundingClientRect().top;
      const row = [...document.querySelectorAll('.messages-content > .message.user')].find(
        (row) => row.getBoundingClientRect().bottom > top,
      );
      const anchor = { id: row.dataset.itemId, offset: row.getBoundingClientRect().top - top };
      viewport.dispatchEvent(new Event('scroll'));
      return anchor;
    });
    await browser.waitUntil(async () => (await count('.messages .message.user')) > beforeScroll);
    const offset = await browser.execute((id) => {
      const viewport = document.querySelector('.messages');
      const row = document.querySelector(`[data-item-id="${id}"]`);
      return row.getBoundingClientRect().top - viewport.getBoundingClientRect().top;
    }, anchor.id);
    assert.ok(Math.abs(offset - anchor.offset) < 3, JSON.stringify({ anchor, offset }));
  });

  it('locks to content rather than blank space after returning and shrinking', async () => {
    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = viewport.scrollHeight;
      viewport.dispatchEvent(new Event('scroll'));
    });
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Scroll switch target', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $('button.thread-select*=Scroll switch target').click();
    await $('button.thread-select*=Large transcript typing').click();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    try {
      for (const screens of [3, 2, 4]) {
        await browser.execute((screens) => {
          const viewport = document.querySelector('.messages');
          const content = document.querySelector('.messages-content');
          content.style.height = `${viewport.clientHeight * screens}px`;
          content.style.overflow = 'hidden';
        }, screens);
        await browser.waitUntil(async () =>
          browser.execute(() => {
            const viewport = document.querySelector('.messages');
            const content = document.querySelector('.messages-content');
            const floor = document.querySelector('.messages-floor');
            const padding = Number.parseFloat(window.getComputedStyle(viewport).paddingBottom);
            // The message box is docked over the transcript's foot; the content ends above it.
            const dock = document
              .querySelector('.conversation-dock')
              .getBoundingClientRect().height;
            return (
              Math.abs(
                floor.getBoundingClientRect().height -
                  content.getBoundingClientRect().height -
                  dock,
              ) < 2 &&
              Math.abs(
                viewport.getBoundingClientRect().bottom -
                  content.getBoundingClientRect().bottom -
                  padding -
                  dock,
              ) < 2 &&
              !document.querySelector('[aria-label="Scroll to latest"]')
            );
          }),
        );
      }
    } finally {
      await browser.execute(() => {
        const content = document.querySelector('.messages-content');
        content.style.height = '';
        content.style.overflow = '';
      });
    }
  });
});
