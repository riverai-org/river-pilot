import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { isDeepStrictEqual } from 'node:util';
import { browser, $ } from '@wdio/globals';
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
  if (response.error) throw new Error(response.error);
  return response.value;
}

const styleWarp = (threadId, input) =>
  invoke('workflow', { threadId, operation: 'style_warp', input });
const styleThread = (threadId, input) =>
  invoke('workflow', { threadId, operation: 'style_thread', input });

/** A sidebar row's name color, font, and size, and the row's background. */
async function row(id) {
  return browser.execute((id) => {
    const element = document.querySelector(`.thread-row[data-thread="${id}"]`);
    const name = window.getComputedStyle(element.querySelector('.thread-label strong'));
    return {
      color: name.color,
      font: name.fontFamily,
      size: name.fontSize,
      background: window.getComputedStyle(element).backgroundColor,
    };
  }, id);
}

/** Computed styles of the warp frame, its name, and a thread name in and out of it. */
async function rendered(warp, member, outsider) {
  return browser.execute(
    (warp, member, outsider) => {
      const frame = document.querySelector(`[data-warp="${warp}"]`);
      const name = frame.querySelector('.warp-name');
      const label = (id) =>
        window.getComputedStyle(
          document.querySelector(`[data-thread="${id}"] .thread-label strong`),
        );
      const inside = label(member);
      const outside = label(outsider);
      const frameStyle = window.getComputedStyle(frame);
      const nameStyle = window.getComputedStyle(name);
      return {
        outline: frameStyle.borderTopColor,
        background: frameStyle.backgroundColor,
        nameColor: nameStyle.color,
        nameFont: nameStyle.fontFamily,
        nameSize: nameStyle.fontSize,
        headerColor: window.getComputedStyle(name.parentElement).color,
        headerSize: window.getComputedStyle(name.parentElement).fontSize,
        thread: {
          color: inside.color,
          font: inside.fontFamily,
          size: inside.fontSize,
        },
        outsider: {
          color: outside.color,
          font: outside.fontFamily,
          size: outside.fontSize,
        },
      };
    },
    warp,
    member,
    outsider,
  );
}

const member = randomUUID();
const outsider = randomUUID();
let warp;
let baseline;

describe('Warp styling', () => {
  it('renders unstyled warps exactly like the theme and keeps styling off by default', async () => {
    for (const [threadId, title] of [
      [member, 'Styled member'],
      [outsider, 'Unwarped thread'],
    ])
      await invoke('workflow', {
        threadId,
        operation: 'create',
        input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
    warp = await invoke('act', {
      action: { action: 'create_warp', name: 'Styled', threads: [member] },
    });
    await $(`[data-warp="${warp.id}"] [data-thread="${member}"]`).waitForDisplayed();
    await $(`[data-thread="${outsider}"]`).waitForDisplayed();

    baseline = await rendered(warp.id, member, outsider);
    assert.deepEqual(baseline.thread, baseline.outsider);
    assert.equal(baseline.thread.size, '13px');
    assert.equal(baseline.nameColor, baseline.headerColor);
    assert.equal(baseline.nameSize, baseline.headerSize);

    await assert.rejects(
      styleWarp(member, { style: { accent: '#ff8800' } }),
      /Warp styling is off/,
    );
    const context = await invoke('backend', { method: 'context', params: { threadId: member } });
    assert.ok(!context.skills.some((skill) => skill.name === 'warp-style'));
  });

  it('applies a style to the warp frame, its name, and only its thread names', async () => {
    await invoke('act', { action: { action: 'set_config', patch: { warpStyling: true } } });
    const context = await invoke('backend', { method: 'context', params: { threadId: member } });
    const skill = context.skills.find((skill) => skill.name === 'warp-style');
    assert.equal(skill?.path, 'river-pilot://skills/warp-style');

    const styled = await styleWarp(member, {
      style: {
        nameFont: 'Menlo, monospace',
        nameSize: 18,
        nameColor: '#00ff00',
        threadSize: 16,
        threadColor: 'rgb(255, 0, 0)',
        background: 'rgb(0, 0, 255)',
        outline: '#ff00ff',
      },
    });
    assert.equal(styled.style.nameSize, 18);
    await browser.waitUntil(async () => {
      const current = await rendered(warp.id, member, outsider);
      return (
        current.thread.size === '16px' &&
        current.thread.color === 'rgb(255, 0, 0)' &&
        current.outline === 'rgb(255, 0, 255)' &&
        current.background === 'rgb(0, 0, 255)'
      );
    });
    const after = await rendered(warp.id, member, outsider);
    assert.equal(after.outline, 'rgb(255, 0, 255)');
    assert.equal(after.background, 'rgb(0, 0, 255)');
    assert.equal(after.nameColor, 'rgb(0, 255, 0)');
    assert.equal(after.nameSize, '18px');
    assert.match(after.nameFont, /Menlo/);
    assert.equal(after.headerSize, baseline.headerSize, 'activity counts keep their size');
    assert.equal(after.thread.color, 'rgb(255, 0, 0)');
    assert.equal(after.thread.font, baseline.thread.font, 'unset properties keep the theme');
    assert.deepEqual(after.outsider, baseline.outsider, 'other threads are untouched');

    const listed = await invoke('workflow', {
      threadId: member,
      operation: 'warp',
      input: { op: 'list' },
    });
    assert.equal(listed.warps.find((entry) => entry.id === warp.id).style.outline, '#ff00ff');
  });

  it('rejects unsafe values without changing the warp, then resets to the theme', async () => {
    await assert.rejects(
      styleWarp(member, {
        style: { background: 'url(https://example.invalid/x.png)', threadSize: 20 },
      }),
      /background must be a CSS color/,
    );
    const unchanged = await rendered(warp.id, member, outsider);
    assert.equal(unchanged.thread.size, '16px');

    const reset = await styleWarp(member, { reset: true });
    assert.equal(reset.style, undefined);
    await browser.waitUntil(async () => {
      const current = await rendered(warp.id, member, outsider);
      return isDeepStrictEqual(current, baseline);
    });
    await invoke('act', { action: { action: 'set_config', patch: { warpStyling: false } } });
  });

  it('styles single threads over their warp, persists them, and resets them', async () => {
    const plain = await row(outsider);
    await assert.rejects(styleThread(outsider, { style: { color: '#00ff00' } }), /styling is off/);
    await invoke('act', { action: { action: 'set_config', patch: { warpStyling: true } } });

    await styleWarp(member, { style: { threadColor: 'rgb(255, 0, 0)', threadSize: 16 } });
    const styled = await styleThread(outsider, {
      thread: member,
      style: { color: 'rgb(0, 128, 0)' },
    });
    assert.equal(styled.id, member, 'any thread can be named');
    await styleThread(outsider, {
      style: { font: 'Menlo, monospace', size: 18, background: 'rgb(255, 255, 0)' },
    });
    await browser.waitUntil(async () => {
      const [inside, outside] = [await row(member), await row(outsider)];
      return (
        inside.color === 'rgb(0, 128, 0)' &&
        outside.size === '18px' &&
        outside.background === 'rgb(255, 255, 0)'
      );
    });
    const inside = await row(member);
    assert.equal(inside.size, '16px', 'unset thread properties fall back to the warp');
    const outside = await row(outsider);
    assert.match(outside.font, /Menlo/);
    assert.equal(outside.color, plain.color);

    const details = await invoke('workflow', {
      threadId: outsider,
      operation: 'details',
      input: { view: 'full' },
    });
    assert.equal(details.thread.style.background, 'rgb(255, 255, 0)');

    await assert.rejects(
      styleThread(outsider, { style: { background: 'var(--accent)' } }),
      /background must be a CSS color/,
    );
    // Backlog rows render outside the warp's section and keep its thread style.
    await invoke('act', { action: { action: 'set_placement', id: member, placement: 'backlog' } });
    const backlog = $('button.section-toggle*=Backlog');
    await backlog.waitForDisplayed();
    // A DOM click leaves the WebDriver pointer where it was, so no row ends up
    // hovered after the sidebar reflows.
    if ((await backlog.getAttribute('aria-expanded')) !== 'true')
      await browser.execute(() =>
        [...document.querySelectorAll('button.section-toggle')]
          .find((toggle) => toggle.textContent.includes('Backlog'))
          .click(),
      );
    await browser.waitUntil(async () => {
      const compact = await row(member);
      return compact.color === 'rgb(0, 128, 0)' && compact.size === '16px';
    });
    await styleThread(member, { reset: true });
    await browser.waitUntil(async () => (await row(member)).color === 'rgb(255, 0, 0)');
    await invoke('act', { action: { action: 'set_placement', id: member, placement: 'active' } });
    await $(`[data-warp="${warp.id}"] [data-thread="${member}"]`).waitForDisplayed();

    await styleThread(outsider, { reset: true });
    await styleWarp(member, { reset: true });
    let last;
    await browser
      .waitUntil(async () => {
        last = { rendered: await rendered(warp.id, member, outsider), row: await row(outsider) };
        return isDeepStrictEqual(last.rendered, baseline) && isDeepStrictEqual(last.row, plain);
      })
      .catch((error) => {
        throw new Error(
          `Reset did not restore the theme: ${JSON.stringify({ last, baseline, plain })}`,
          {
            cause: error,
          },
        );
      });
  });
});
