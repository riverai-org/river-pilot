import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { setTheme } from './theme.mjs';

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

async function createThread(title) {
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
  await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
  await browser.waitUntil(async () => (await $('.title-bar h1').getText()) === title, {
    timeoutMsg: `${title} never opened`,
  });
  return id;
}

async function assertPopoverInViewport() {
  const metrics = await browser.execute(() => {
    const dialog = document.querySelector('.share-popover[role="dialog"]');
    if (!dialog) return null;
    const rect = dialog.getBoundingClientRect();
    const style = window.getComputedStyle(dialog);
    return {
      left: rect.left,
      top: rect.top,
      right: rect.right,
      bottom: rect.bottom,
      width: rect.width,
      height: rect.height,
      innerWidth: window.innerWidth,
      innerHeight: window.innerHeight,
      color: style.color,
      backgroundColor: style.backgroundColor,
    };
  });
  assert.ok(metrics, 'SharePopover dialog must exist in DOM');
  assert.ok(metrics.width > 200, `SharePopover width too small: ${metrics.width}`);
  assert.ok(metrics.height > 60, `SharePopover height too small: ${metrics.height}`);
  assert.ok(metrics.left >= 0, `SharePopover clipped left: ${metrics.left}`);
  assert.ok(metrics.top >= 0, `SharePopover clipped top: ${metrics.top}`);
  assert.ok(
    metrics.right <= metrics.innerWidth + 1,
    `SharePopover clipped right: ${metrics.right} > ${metrics.innerWidth}`,
  );
  assert.ok(
    metrics.bottom <= metrics.innerHeight + 1,
    `SharePopover clipped bottom: ${metrics.bottom} > ${metrics.innerHeight}`,
  );
  assert.notEqual(
    metrics.color,
    metrics.backgroundColor,
    'SharePopover text and background must have distinct theme colors',
  );
  return metrics;
}

async function maybeScreenshot(name) {
  const dir = process.env.RIVER_PILOT_TEST_RESULTS;
  if (!dir) return;
  await mkdir(dir, { recursive: true });
  await browser.saveScreenshot(join(dir, `${name}.png`));
}

describe('Artifact sharing UI', () => {
  it('renders Share trigger on files, plans, and briefs, navigates to Active Shares, and keeps layout legible in light and dark themes', async () => {
    await $('.status-bar').waitForExist();
    const threadId = await createThread('Artifact Share E2E');

    // 1. Open a workspace Markdown file and verify Share trigger + popover.
    const docPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'share-demo.md');
    await writeFile(docPath, '# Shared Report\n\nLive artifact sharing check.\n');
    await invoke('workflow', {
      threadId,
      operation: 'ui',
      input: { action: 'open_document', document: docPath },
    });

    const shareButton = $(
      '.workspace-document-actions .document-file-actions button.share-trigger-button[aria-label="Share"]',
    );
    await shareButton.waitForDisplayed({ timeout: 10_000 });
    await setTheme('dark');
    await shareButton.click();

    const popover = () => $('.share-popover[role="dialog"][aria-label="Share artifact"]');
    await popover().waitForDisplayed({ timeout: 10_000 });
    await browser.waitUntil(async () => !(await popover().$('.share-loading').isExisting()), {
      timeoutMsg: 'SharePopover stayed in loading state',
    });

    const darkMetrics = await assertPopoverInViewport();
    await maybeScreenshot('desktop-share-file-dark');

    // Switch to light theme while popover is open and verify theme tokens update cleanly.
    await setTheme('light');
    const lightMetrics = await assertPopoverInViewport();
    assert.notEqual(
      lightMetrics.backgroundColor,
      darkMetrics.backgroundColor,
      'SharePopover background must respond to light/dark theme switches',
    );
    await maybeScreenshot('desktop-share-file-light');

    // Escape closes the popover and restores focus to the Share trigger button.
    await browser.keys('Escape');
    await popover().waitForExist({ reverse: true });
    const focusedShareTrigger = await browser.execute(() => {
      const trigger = document.querySelector(
        '.workspace-document-actions .document-file-actions button.share-trigger-button[aria-label="Share"]',
      );
      return Boolean(trigger && document.activeElement === trigger);
    });
    assert.equal(
      focusedShareTrigger,
      true,
      'Escape must restore keyboard focus to the Share trigger button',
    );

    // Reopen and verify the default OSS provider (`github-gist`, labeled "Anyone with
    // the link" — never "Private" — and NOT `github-branch`), then open Settings → Sharing
    // to verify Active Shares.
    const listedProviders = await invoke('workflow', {
      threadId,
      operation: 'share_providers',
      input: {},
    });
    const providers = listedProviders?.providers ?? [];
    const providerIds = providers.map((p) => p.id);
    assert.ok(
      providerIds.includes('github-gist'),
      `expected default github-gist provider in share_providers: ${providerIds.join(', ')}`,
    );
    assert.ok(
      !providerIds.includes('github-branch'),
      `github-branch must not be registered: ${providerIds.join(', ')}`,
    );
    const gistProvider = providers.find((p) => p.id === 'github-gist');
    assert.equal(gistProvider?.audienceKind, 'anyone_with_link');
    assert.equal(gistProvider?.audienceLabel, 'Anyone with the link');

    await shareButton.click();
    await popover().waitForDisplayed();
    const providerSelect = popover().$('select[aria-label="Share provider"]');
    if (await providerSelect.isExisting()) {
      await providerSelect.selectByAttribute('value', 'github-gist');
    }
    const gistText = await popover().getText();
    assert.match(gistText, /GitHub\s*·\s*Gist/i);
    assert.doesNotMatch(gistText, /\bPrivate\b/);
    const settingsBtn = popover().$('button=Settings → Active Shares');
    if (await settingsBtn.isExisting()) {
      await settingsBtn.click();
    } else {
      assert.match(gistText, /Anyone with the link/i);
      await browser.keys('Escape');
      await popover().waitForExist({ reverse: true });
      await browser.executeAsync((done) => {
        window.__TAURI__.event.emit('river-pilot-open-settings', null).then(done);
      });
      await $('.settings-window').waitForDisplayed();
      await $('.settings-nav').$('button=Sharing').click();
    }

    await $('.settings-window').waitForDisplayed();
    const activeShares = $('.active-shares-section');
    await activeShares.waitForDisplayed();
    await maybeScreenshot('desktop-active-shares-light');
    await $('.settings-footer').$('button=Done').click();
    await $('.settings-window').waitForExist({ reverse: true });

    // 2. Create a Plan and verify the Share trigger renders on the Plan pane.
    await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: {
        name: 'Rollout Plan',
        overview: 'Verify share trigger on plans',
        plan: '## Steps\n\n- Check share trigger\n',
        todos: [],
      },
    });
    await $('.workspace-panel:not([hidden]) .plan-preview').waitForDisplayed();
    const planShareButton = $(
      '.workspace-document-actions .document-file-actions button.share-trigger-button[aria-label="Share"]',
    );
    await planShareButton.waitForDisplayed();

    // 3. Create and open a Brief and verify the Share trigger renders on the Brief bar.
    const brief = await invoke('workflow', {
      threadId,
      operation: 'create_brief',
      input: {
        title: 'Weekly Brief',
        summary: 'Summary of progress',
        text: '# Weekly Brief\n\nEverything is on track.\n',
      },
    });
    assert.ok(brief?.id, 'create_brief must return a brief id');
    await invoke('workflow', {
      threadId,
      operation: 'ui',
      input: { action: 'open_document', document: `artifact:${brief.id}` },
    });
    await $('.workspace-panel:not([hidden]) .brief-bar').waitForDisplayed();
    const briefShareButton = $(
      '.workspace-panel:not([hidden]) .brief-bar button.share-trigger-button[aria-label="Share"]',
    );
    await briefShareButton.waitForDisplayed();

    // Restore dark theme cleanly before finishing.
    await setTheme('dark');
  });
});
