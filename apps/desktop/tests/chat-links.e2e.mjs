import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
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

async function createThread(title) {
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  return id;
}

describe('Chat links UX', () => {
  it('renders clean links, resolves files with zero layout shift, and offers minimal hover/menu copy', async () => {
    await $('.status-bar').waitForExist();
    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    fs.writeFileSync(path.join(workspace, 'demo.txt'), 'line 1\nline 2\nline 3\n');

    const other = await createThread('Reference target');
    const thread = await createThread('Chat links showcase');
    await $(`.thread-row[data-thread="${thread}"] .thread-select`).click();

    const composer = $('textarea[aria-label="Message"]');
    await composer.waitForDisplayed();

    const message = [
      'Literal https://example.com/demo, autolink www.example.com/guide, and [Docs](https://docs.rs/tokio).',
      'File [demo](demo.txt#L2) and nested [`demo.txt#L2`](demo.txt#L2) and missing `src/does-not-exist.ts`.',
      'Plain code: `process.env` `example.com` `1.2.3`.',
      `Thread: [@Reference target](thread:${other}).`,
    ].join('\n');

    await composer.setValue(message);
    await $('button[aria-label="Send"]').click();

    const userMessage = $('.message.user .markdown');
    await userMessage.waitForExist({ timeout: 15000 });

    // 1. False-positive inline code tokens stay plain <code>, not file chips.
    const plainCode = await browser.execute(() => {
      const codes = [...document.querySelectorAll('.message.user .markdown code')];
      return ['process.env', 'example.com', '1.2.3'].map((text) => {
        const el = codes.find((node) => node.textContent === text);
        return {
          found: !!el,
          insideLink: !!el?.closest('a.file-reference'),
        };
      });
    });
    assert.deepEqual(plainCode, [
      { found: true, insideLink: false },
      { found: true, insideLink: false },
      { found: true, insideLink: false },
    ]);

    // 2. Nested backticked file link renders one outer chip (no nested <a>).
    const fileChips = await $$('.message.user .markdown a.file-reference');
    assert.equal(fileChips.length, 3);
    assert.equal(await fileChips[1].getAttribute('href'), 'demo.txt#L2');

    // 3. Clean external links (no trailing arrow) + snug hover bar with bridge + non-redundant destination.
    const webLinks = await $$('.message.user .markdown a.web-link');
    assert.equal(webLinks.length, 3);

    const arrowContent = await browser.execute(() => {
      const el = document.querySelector('.message.user .markdown a.web-link');
      return window.getComputedStyle(el, '::after').content;
    });
    assert.equal(arrowContent, 'none');

    // Literal https:// URL omits redundant destination text.
    await browser.execute(() => {
      const el = document.querySelectorAll('.message.user .markdown a.web-link')[0];
      el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    const hoverBar = $('.link-hover-bar:popover-open');
    await hoverBar.waitForDisplayed({ timeout: 5000 });
    assert.equal(await hoverBar.$('.link-hover-dest').isExisting(), false);
    assert.equal(await hoverBar.$('button[aria-label="Copy URL"]').isExisting(), true);
    assert.equal(
      await hoverBar.$('button[aria-label="Open in default browser"]').isExisting(),
      true,
    );
    const expectedExternalTitle = await browser.execute(() =>
      window.navigator.platform.toLowerCase().includes('mac')
        ? 'Open in default browser (⌘-click)'
        : 'Open in default browser (Ctrl+click)',
    );
    assert.equal(
      await hoverBar.$('button[aria-label="Open in default browser"]').getAttribute('title'),
      expectedExternalTitle,
    );

    // Snug positioning (<= 5px gap) + gap-only ::before hover bridge that never intercepts link clicks.
    const barGeometry = await browser.execute(() => {
      const link = document.querySelectorAll('.message.user .markdown a.web-link')[0];
      const bar = document.querySelector('.link-hover-bar:popover-open');
      const linkRect = link.getBoundingClientRect();
      const barRect = bar.getBoundingClientRect();
      const bridge = window.getComputedStyle(bar, '::before');
      const gap =
        bar.dataset.side === 'below'
          ? barRect.top - linkRect.bottom
          : linkRect.top - barRect.bottom;
      const midX = (barRect.left + barRect.right) / 2;
      const gapMidY =
        bar.dataset.side === 'below' ? linkRect.bottom + gap / 2 : barRect.bottom + gap / 2;
      const linkNearEdgeY = bar.dataset.side === 'below' ? linkRect.bottom - 2 : linkRect.top + 2;
      const hitInGap = document.elementFromPoint(midX, gapMidY);
      const hitOnLinkEdge = document.elementFromPoint(midX, linkNearEdgeY);
      return {
        side: bar.dataset.side,
        gap,
        bridgeHeight: parseFloat(bridge.height),
        bridgePointerEvents: bridge.pointerEvents,
        gapHitsBar: !!hitInGap && bar.contains(hitInGap),
        linkEdgeHitsLink: !!hitOnLinkEdge && link.contains(hitOnLinkEdge),
      };
    });
    assert.ok(barGeometry.side === 'above' || barGeometry.side === 'below');
    assert.ok(
      barGeometry.gap >= 1 && barGeometry.gap <= 5,
      `expected snug gap, got ${barGeometry.gap}`,
    );
    assert.equal(barGeometry.bridgePointerEvents, 'auto');
    assert.equal(barGeometry.gapHitsBar, true, 'gap midpoint should hit hover bridge');
    assert.equal(
      barGeometry.linkEdgeHitsLink,
      true,
      'hover bridge must not overlap or intercept clicks on the link',
    );

    // www.* autolink upgraded to https:// also omits redundant destination text.
    await browser.execute(() => {
      const el = document.querySelectorAll('.message.user .markdown a.web-link')[1];
      el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    await browser.waitUntil(
      async () => !(await $('.link-hover-bar:popover-open .link-hover-dest').isExisting()),
      { timeout: 5000 },
    );

    // Labeled web link shows domain/path destination and copies URL.
    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      const el = document.querySelectorAll('.message.user .markdown a.web-link')[2];
      el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    await browser.waitUntil(
      async () =>
        (await $('.link-hover-bar:popover-open .link-hover-dest').isExisting()) &&
        (await $('.link-hover-bar:popover-open .link-hover-dest').getText()) === 'docs.rs/tokio',
      { timeout: 5000 },
    );
    await $('.link-hover-bar:popover-open button[aria-label="Copy URL"]').click();
    await browser.waitUntil(
      async () =>
        (await browser.execute(() => window.__riverPilotClipboard)) === 'https://docs.rs/tokio',
      { timeout: 5000 },
    );

    // 4. Unified instant right-click context menu on web links and file chips (zero classify_path IPC).
    await browser.execute(() => {
      window.__riverPilotClipboard = undefined;
      const el = document.querySelectorAll('.message.user .markdown a.file-reference')[0];
      el.dispatchEvent(
        new MouseEvent('contextmenu', {
          bubbles: true,
          cancelable: true,
          clientX: 80,
          clientY: 80,
        }),
      );
    });
    const fileMenu = $('.context-menu');
    await fileMenu.waitForDisplayed({ timeout: 5000 });
    const copyPathBtn = fileMenu.$('button=Copy path');
    assert.equal(await copyPathBtn.isEnabled(), true);
    await copyPathBtn.click();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__riverPilotClipboard)) === 'demo.txt',
      { timeout: 5000 },
    );

    // 5. Gated slow classify_path shows zero-layout-shift border shimmer (never "Checking…"), then opens side panel.
    const widthBefore = await browser.execute(() => {
      const chip = document.querySelectorAll('.message.user .markdown a.file-reference')[0];
      const originalFetch = window.fetch;
      const classifyUrl = window.__TAURI_INTERNALS__.convertFileSrc('classify_path', 'ipc');
      window.__restoreClassifyGate = () => {
        window.fetch = originalFetch;
      };
      window.__releaseClassify = undefined;
      window.fetch = (input, options) => {
        if (input === classifyUrl) {
          return new Promise((resolve) => {
            window.__releaseClassify = () => resolve(originalFetch(input, options));
          });
        }
        return originalFetch(input, options);
      };
      return chip.getBoundingClientRect().width;
    });

    try {
      await fileChips[0].click();
      await browser.waitUntil(
        async () => (await fileChips[0].getAttribute('data-resolving')) === 'true',
        {
          timeout: 5000,
          timeoutMsg: 'data-resolving shimmer never activated on gated classify_path',
        },
      );
      const during = await browser.execute(() => {
        const chip = document.querySelectorAll('.message.user .markdown a.file-reference')[0];
        return {
          text: chip.textContent,
          width: chip.getBoundingClientRect().width,
        };
      });
      assert.equal(during.text, 'demo');
      assert.ok(
        Math.abs(during.width - widthBefore) < 0.5,
        `file chip width shifted during resolve: before=${widthBefore}, during=${during.width}`,
      );
      await browser.execute(() => window.__releaseClassify?.());
      await browser.waitUntil(
        async () => (await fileChips[0].getAttribute('data-resolving')) === null,
        { timeout: 5000 },
      );
    } finally {
      await browser.execute(() => window.__restoreClassifyGate?.());
    }

    // Side panel opens demo.txt.
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          [...document.querySelectorAll('.workspace-tab, .cm-content')].some(
            (el) => el.textContent?.includes('demo.txt') || el.textContent?.includes('line 2'),
          ),
        ),
      { timeout: 10000, timeoutMsg: 'side panel never opened demo.txt' },
    );

    // 6. Clicking a missing file shows the anchored missing-file popover with Copy path + Find in workspace.
    await fileChips[2].click();
    const missingPopover = $('.link-missing-popover:popover-open');
    await missingPopover.waitForDisplayed({ timeout: 5000 });
    assert.equal(await fileChips[2].getAttribute('data-missing'), 'true');
    assert.equal(await missingPopover.$('button=Copy path').isExisting(), true);
    assert.equal(await missingPopover.$('button=Find in workspace').isExisting(), true);
    await browser.keys('Escape');
    await missingPopover.waitForExist({ reverse: true, timeout: 5000 });

    // 7. Clicking chat links (file, plan, thread) while text is already selected and the
    //    floating Quote in message (Cmd+E) button is visible MUST open the link cleanly and
    //    clear the stale selection, whereas dragging across a link to select text MUST NOT.
    const plan = await invoke('workflow', {
      threadId: thread,
      operation: 'create_plan',
      input: {
        name: 'Selection link plan',
        overview: 'Verify plan chip clicks while text is selected',
        plan: '# Selection link plan\n\nReady to click.\n',
      },
    });
    const planId = plan.id;
    // Close open workspace tabs so we can cleanly verify links opening them.
    await browser.execute(() => {
      for (const btn of document.querySelectorAll('.editor-tab .close-tab')) btn.click();
    });
    await composer.setValue(
      `Highlight this phrase first, then open [Docs](https://docs.rs/tokio), [demo.txt](demo.txt#L2), [Selection link plan](plan:${planId}), or [@Reference target](thread:${other}).`,
    );
    await $('button[aria-label="Send"]').click();
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          [...document.querySelectorAll('.message.user .markdown')].some((el) =>
            el.textContent?.includes('Highlight this phrase first'),
          ),
        ),
      { timeout: 15000 },
    );

    const selectChatPhrase = async (phrase) => {
      await browser.execute((phrase) => {
        const msgs = [...document.querySelectorAll('.message.user .markdown')];
        const msg = msgs[msgs.length - 1];
        const walker = document.createTreeWalker(msg, window.NodeFilter.SHOW_TEXT);
        let node = walker.nextNode();
        while (node && !node.data.includes(phrase)) node = walker.nextNode();
        if (!node) throw new Error(`Missing phrase "${phrase}"`);
        const start = node.data.indexOf(phrase);
        const range = document.createRange();
        range.setStart(node, start);
        range.setEnd(node, start + phrase.length);
        document.activeElement?.blur();
        msg.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0 }));
        window.getSelection().removeAllRanges();
        window.getSelection().addRange(range);
        window.dispatchEvent(new window.PointerEvent('pointerup', { button: 0 }));
      }, phrase);
      await $('button[aria-label="Quote in message"]').waitForDisplayed({ timeout: 5000 });
    };

    // 7a. File link opens while text is selected & Quote button is visible.
    await selectChatPhrase('Highlight this phrase');
    const lastMsg = (await $$('.message.user .markdown')).at(-1);
    await lastMsg.$('a.file-reference').click();
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          [...document.querySelectorAll('.editor-tab')].some((el) =>
            el.textContent?.includes('demo.txt'),
          ),
        ),
      { timeout: 10000, timeoutMsg: 'file link did not open while text was selected' },
    );
    assert.equal(await browser.execute(() => window.getSelection()?.toString() ?? ''), '');
    await $('button[aria-label="Quote in message"]').waitForExist({ reverse: true, timeout: 5000 });

    // 7b. Plan chip (<button>) opens while text is selected & Quote button is visible.
    await selectChatPhrase('Highlight this phrase');
    await lastMsg.$('button.plan-reference').waitForDisplayed({ timeout: 5000 });
    await lastMsg.$('button.plan-reference').click();
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          [...document.querySelectorAll('.workspace-panel:not([hidden]) .plan-preview')].some(
            (el) => el.textContent?.includes('Ready to click'),
          ),
        ),
      { timeout: 10000, timeoutMsg: 'plan chip did not open while text was selected' },
    );
    assert.equal(await browser.execute(() => window.getSelection()?.toString() ?? ''), '');
    await $('button[aria-label="Quote in message"]').waitForExist({ reverse: true, timeout: 5000 });

    // 7c. Dragging across a link (pointerdown -> drag creating selection -> pointerup -> click)
    //     selects text without activating the file link.
    await browser.execute(() => {
      for (const btn of document.querySelectorAll('.editor-tab .close-tab')) btn.click();
    });
    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          [...document.querySelectorAll('.editor-tab')].every(
            (el) => !el.textContent?.includes('demo.txt'),
          ),
        ),
      { timeout: 5000, timeoutMsg: 'demo.txt tab did not finish closing' },
    );
    const dragDiag = await browser.execute(() => {
      const msgs = [...document.querySelectorAll('.message.user .markdown')];
      const msg = msgs[msgs.length - 1];
      const fileLink = msg.querySelector('a.file-reference');
      const rect = fileLink.getBoundingClientRect();
      const startX = Math.round(rect.left + 4);
      const endX = Math.round(rect.right - 4);
      const midY = Math.round(rect.top + rect.height / 2);
      fileLink.dispatchEvent(
        new window.PointerEvent('pointerdown', {
          bubbles: true,
          cancelable: true,
          button: 0,
          clientX: startX,
          clientY: midY,
        }),
      );
      const range = document.createRange();
      range.selectNodeContents(fileLink);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      window.dispatchEvent(
        new window.PointerEvent('pointermove', {
          bubbles: true,
          button: 0,
          buttons: 1,
          clientX: endX,
          clientY: midY,
        }),
      );
      window.dispatchEvent(
        new window.PointerEvent('pointerup', {
          bubbles: true,
          button: 0,
          clientX: endX,
          clientY: midY,
        }),
      );
      fileLink.dispatchEvent(
        new window.MouseEvent('click', {
          bubbles: true,
          cancelable: true,
          button: 0,
          detail: 1,
          clientX: endX,
          clientY: midY,
        }),
      );
      return window.getSelection()?.toString() ?? '';
    });
    assert.ok(
      dragDiag.includes('demo.txt'),
      `dragging across file link did not keep selection: ${JSON.stringify(dragDiag)}`,
    );
    assert.equal(
      await browser.execute(() =>
        [...document.querySelectorAll('.editor-tab')].some((el) =>
          el.textContent?.includes('demo.txt'),
        ),
      ),
      false,
      'dragging across file link unexpectedly opened demo.txt',
    );

    // 7d. Modifier-click (Cmd+click on macOS / Ctrl+click on Linux) opens a chat web link
    //     directly in the system default browser (plugin:opener|open_url) without opening an
    //     in-app browser tab, works cleanly while text is selected (dismissing the Quote button),
    //     and still suppresses drag-to-select across the link; plain click keeps in-app tab routing.
    await browser.execute(() => {
      window.__openedExternalUrls = [];
      window.__openedBrowserTabs = [];
      const originalFetch = window.fetch;
      const openUrlIpc = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
      const hadMacDataset = 'mac' in document.documentElement.dataset;
      const prevMacDataset = document.documentElement.dataset.mac;
      document.documentElement.dataset.mac = '';
      const onBrowserTab = (event) => {
        window.__openedBrowserTabs.push(event.detail?.url);
        event.stopImmediatePropagation();
      };
      window.addEventListener('river-pilot-open-workspace-browser', onBrowserTab, true);
      window.fetch = (input, options) => {
        if (input === openUrlIpc) {
          const payload = typeof options?.body === 'string' ? JSON.parse(options.body) : {};
          window.__openedExternalUrls.push(payload.url);
          return Promise.resolve(
            new window.Response('null', {
              status: 200,
              headers: { 'content-type': 'application/json' },
            }),
          );
        }
        return originalFetch(input, options);
      };
      window.__restoreExternalLinkProbe = () => {
        window.fetch = originalFetch;
        window.removeEventListener('river-pilot-open-workspace-browser', onBrowserTab, true);
        if (hadMacDataset) document.documentElement.dataset.mac = prevMacDataset;
        else delete document.documentElement.dataset.mac;
      };
    });
    try {
      const dispatchWebLinkClick = async (modifier) =>
        await browser.execute((modifier) => {
          const msgs = [...document.querySelectorAll('.message.user .markdown')];
          const msg = msgs[msgs.length - 1];
          const link = msg.querySelector('a.web-link');
          const rect = link.getBoundingClientRect();
          const x = Math.round(rect.left + rect.width / 2);
          const y = Math.round(rect.top + rect.height / 2);
          const isMac = window.navigator.platform.toLowerCase().includes('mac');
          const mods =
            modifier === 'external'
              ? isMac
                ? { metaKey: true }
                : { ctrlKey: true }
              : modifier === 'other'
                ? isMac
                  ? { ctrlKey: true }
                  : { metaKey: true }
                : {};
          const init = {
            bubbles: true,
            cancelable: true,
            button: 0,
            clientX: x,
            clientY: y,
            ...mods,
          };
          link.dispatchEvent(new window.PointerEvent('pointerdown', init));
          link.dispatchEvent(new window.MouseEvent('mousedown', init));
          link.dispatchEvent(new window.PointerEvent('pointerup', init));
          link.dispatchEvent(new window.MouseEvent('mouseup', init));
          link.dispatchEvent(new window.MouseEvent('click', { ...init, detail: 1 }));
        }, modifier);

      // Plain click routes to the in-app browser tab, not the external OS opener.
      await dispatchWebLinkClick('plain');
      assert.deepEqual(await browser.execute(() => window.__openedBrowserTabs), [
        'https://docs.rs/tokio',
      ]);
      assert.deepEqual(await browser.execute(() => window.__openedExternalUrls), []);

      // Opposite modifier (Ctrl+click on macOS, Meta+click on Linux) does not open external browser.
      await browser.execute(() => {
        window.__openedBrowserTabs = [];
        window.__openedExternalUrls = [];
      });
      await dispatchWebLinkClick('other');
      assert.deepEqual(await browser.execute(() => window.__openedExternalUrls), []);
      assert.deepEqual(await browser.execute(() => window.__openedBrowserTabs), [
        'https://docs.rs/tokio',
      ]);

      // Platform external-browser modifier click while text is selected opens system default browser,
      // does not open an in-app browser tab, and clears the stale selection + Quote button.
      await browser.execute(() => {
        window.__openedBrowserTabs = [];
        window.__openedExternalUrls = [];
      });
      await selectChatPhrase('Highlight this phrase');
      await dispatchWebLinkClick('external');
      assert.deepEqual(await browser.execute(() => window.__openedExternalUrls), [
        'https://docs.rs/tokio',
      ]);
      assert.deepEqual(await browser.execute(() => window.__openedBrowserTabs), []);
      assert.equal(await browser.execute(() => window.getSelection()?.toString() ?? ''), '');
      await $('button[aria-label="Quote in message"]').waitForExist({
        reverse: true,
        timeout: 5000,
      });

      // Dragging across the web link while holding the external modifier preserves selection
      // and triggers neither the external browser nor the in-app browser tab.
      await browser.execute(() => {
        window.__openedBrowserTabs = [];
        window.__openedExternalUrls = [];
      });
      const modDragText = await browser.execute(() => {
        const msgs = [...document.querySelectorAll('.message.user .markdown')];
        const msg = msgs[msgs.length - 1];
        const link = msg.querySelector('a.web-link');
        const rect = link.getBoundingClientRect();
        const startX = Math.round(rect.left + 2);
        const endX = Math.round(rect.right - 2);
        const midY = Math.round(rect.top + rect.height / 2);
        const isMac = window.navigator.platform.toLowerCase().includes('mac');
        const mods = isMac ? { metaKey: true } : { ctrlKey: true };
        link.dispatchEvent(
          new window.PointerEvent('pointerdown', {
            bubbles: true,
            cancelable: true,
            button: 0,
            buttons: 1,
            clientX: startX,
            clientY: midY,
            ...mods,
          }),
        );
        const range = document.createRange();
        range.selectNodeContents(link);
        window.getSelection().removeAllRanges();
        window.getSelection().addRange(range);
        window.dispatchEvent(
          new window.PointerEvent('pointermove', {
            bubbles: true,
            button: 0,
            buttons: 1,
            clientX: endX,
            clientY: midY,
            ...mods,
          }),
        );
        window.dispatchEvent(
          new window.PointerEvent('pointerup', {
            bubbles: true,
            button: 0,
            clientX: endX,
            clientY: midY,
            ...mods,
          }),
        );
        link.dispatchEvent(
          new window.MouseEvent('click', {
            bubbles: true,
            cancelable: true,
            button: 0,
            detail: 1,
            clientX: endX,
            clientY: midY,
            ...mods,
          }),
        );
        return window.getSelection()?.toString() ?? '';
      });
      assert.equal(modDragText, 'Docs');
      assert.deepEqual(await browser.execute(() => window.__openedExternalUrls), []);
      assert.deepEqual(await browser.execute(() => window.__openedBrowserTabs), []);
      await browser.execute(() => window.getSelection()?.removeAllRanges());
    } finally {
      await browser.execute(() => window.__restoreExternalLinkProbe?.());
    }

    // 7e. Normal click on the thread chip (<button>) while text is selected & Quote button is visible switches threads.
    await selectChatPhrase('Highlight this phrase');
    await lastMsg.$('button.thread-mention').click();
    await browser.waitUntil(
      async () =>
        await $(`.thread-row[data-thread="${other}"]`)
          .getAttribute('class')
          .then((c) => c.includes('selected')),
      { timeout: 10000, timeoutMsg: 'thread chip did not open while text was selected' },
    );
  });
});
