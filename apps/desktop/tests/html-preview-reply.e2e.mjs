import assert from 'node:assert/strict';
import { createHash, randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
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

const FRAME = '.workspace-panel:not([hidden]) .file-preview iframe.html-preview';
const BANNER = '.html-preview-permission';
const NOTICE = '.html-preview-notice';
const TOGGLE = '.html-preview-replies-toggle';
const ALLOWED = `${TOGGLE}[aria-pressed="true"]`;
const BLOCKED = `${TOGGLE}[aria-pressed="false"]`;

const sha256Hex = (text) => createHash('sha256').update(text).digest('hex');

describe('Opt-in interactive HTML page replies', () => {
  it('persists Always and Never grants per (thread, file) across switches, reloads, and edits while keeping every guard', async function () {
    if (process.platform !== 'linux') this.skip();
    await $('.sidebar').waitForExist();

    const installObserver = () =>
      browser.execute(() => {
        window.__replyAcks = [];
        window.__replyPoints = null;
        window.__timersFired = 0;
        if (!window.__replyObserverInstalled) {
          window.__replyObserverInstalled = true;
          window.addEventListener('message', (event) => {
            if (event.data && typeof event.data === 'object') {
              if (event.data.__replyPoints) window.__replyPoints = event.data.__replyPoints;
              if (event.data.__replyAck) window.__replyAcks.push(event.data.__replyAck);
              if (event.data.__timerFired) window.__timersFired += 1;
            }
          });
        }
      });

    await installObserver();

    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Interactive form thread', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();
    await composer.setValue('Keep my unsent draft');

    /** A form page whose button replies once per click, with a second message and a timer's. */
    const formPage = (heading) =>
      `<!doctype html><html><body style="margin:0;padding:16px;font:16px sans-serif">
        <p>${heading}</p>
        <button id="choose" style="padding:12px 20px;font-size:16px">Use SQLite</button>
        <script>
          // Load-time reply without user click must ALWAYS be ignored.
          parent.postMessage({ type: 'river-pilot.reply', text: 'Unsolicited load reply' }, '*');
          const btn = document.getElementById('choose');
          const reportPoint = () => {
            const r = btn.getBoundingClientRect();
            parent.postMessage({
              __replyPoints: { x: r.left + r.width / 2, y: r.top + r.height / 2 },
            }, '*');
          };
          btn.addEventListener('click', () => {
            parent.postMessage({
              type: 'river-pilot.reply',
              text: 'Use SQLite',
              data: { storage: 'sqlite' },
            }, '*');
            // A second message from the same click must never reach River Pilot's strip.
            parent.postMessage({ type: 'river-pilot.reply', text: 'Second from one click' }, '*');
            setTimeout(() => {
              parent.postMessage({ type: 'river-pilot.reply', text: 'Timer after click' }, '*');
              parent.postMessage({ __timerFired: true }, '*');
            }, 50);
          });
          window.addEventListener('message', (event) => {
            if (event.source !== window.parent || !event.data) return;
            if (event.data.type === 'river-pilot.ack') {
              parent.postMessage({ __replyAck: event.data.status }, '*');
            } else if (event.data.type === 'test-measure') {
              reportPoint();
            }
          });
          requestAnimationFrame(reportPoint);
        </script>
      </body></html>`;
    const formPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'decision.html');
    await writeFile(formPath, formPage('Pick a storage engine'));

    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: formPath },
    });
    await $(FRAME).waitForDisplayed();
    await browser.waitUntil(() => browser.execute(() => window.__replyPoints !== null));

    let clicks = 0;
    const clickChoose = async () => {
      // An earlier click's timer fires first, so its late message never meets this gesture.
      await clicksSettled();
      clicks += 1;
      const target = await browser.execute((selector) => {
        const box = document.querySelector(selector).getBoundingClientRect();
        const pt = window.__replyPoints;
        return { x: box.left + pt.x, y: box.top + pt.y, width: window.innerWidth };
      }, FRAME);
      await invoke('test_gdk_input', {
        input: {
          kind: 'drag',
          x: target.x,
          y: target.y,
          toX: target.x,
          toY: target.y,
          width: target.width,
        },
      });
    };

    /** Every click so far has had its timer fire: nothing more of theirs is on its way. */
    const clicksSettled = () =>
      browser.waitUntil(async () => (await browser.execute(() => window.__timersFired)) >= clicks, {
        timeoutMsg: "the page's timers never fired",
      });
    /**
     * Clicks until the stripe asks, each click's timer fired before the next:
     * a late timer message never meets the next click's gesture.
     */
    const clickUntilBanner = (timeoutMsg) =>
      browser.waitUntil(
        async () => {
          await clickChoose();
          await clicksSettled();
          return $(BANNER).isExisting();
        },
        { timeoutMsg },
      );
    const ackCount = (status) =>
      browser.execute(
        (status) => window.__replyAcks.filter((each) => each === status).length,
        status,
      );
    const untilAcks = (status, count, timeoutMsg) =>
      browser.waitUntil(async () => (await ackCount(status)) >= count, { timeoutMsg });
    /** Waits for the preview to show a freshly loaded page, after `reload` makes it reload. */
    const reloaded = async (reload) => {
      await clicksSettled();
      await browser.execute(() => {
        window.__replyPoints = null;
      });
      await reload();
      // Only a freshly loaded page posts its button's place; the frame is looked
      // up after that, so an old tab's frame on its way out is never the one waited on.
      await browser.waitUntil(() => browser.execute(() => window.__replyPoints !== null), {
        timeoutMsg: 'the preview never loaded its page again',
      });
      await $(FRAME).waitForDisplayed();
    };
    /** Reloads the entire app window and re-attaches the test message observer. */
    const refreshWindow = async (threadId) => {
      await clicksSettled();
      await browser.refresh();
      await $('.sidebar').waitForExist();
      await $(`.thread-row.selected[data-thread="${threadId}"]`).waitForExist();
      await $(FRAME).waitForDisplayed();
      clicks = 0;
      await installObserver();
      await browser.waitUntil(
        async () => {
          await browser.execute((selector) => {
            document
              .querySelector(selector)
              ?.contentWindow?.postMessage({ type: 'test-measure' }, '*');
          }, FRAME);
          return browser.execute(() => window.__replyPoints !== null);
        },
        { timeoutMsg: 'the preview never answered measurement after window refresh' },
      );
    };
    /** Answers the stripe Always: its held reply is sent, and the action row's icon says replies are allowed. */
    const always = async () => {
      const before = await ackCount('sent');
      await $(BANNER).$('button=Always').click();
      await $(BANNER).waitForExist({ reverse: true });
      await untilAcks('sent', before + 1, 'Always did not send the held reply');
      await $(ALLOWED).waitForDisplayed();
      assert.equal(await $(ALLOWED).getAttribute('aria-label'), 'Page replies allowed');
    };
    const never = async () => {
      const before = await ackCount('dismissed');
      await $(BANNER).$('button=Never').click();
      await $(BANNER).waitForExist({ reverse: true });
      await untilAcks('dismissed', before + 1, 'Never did not dismiss the held reply');
    };
    const setReplies = async (on) => {
      await invoke('act', { action: { action: 'set_config', patch: { pageReplies: on } } });
    };

    // 1. Off by default: no skill, and a click asks nothing.
    const beforeCtx = await invoke('backend', { method: 'context', params: { threadId: id } });
    assert.ok(
      !beforeCtx.skills.some((skill) => skill.name === 'interactive-page'),
      'interactive-page skill must not be listed while pageReplies is off',
    );
    await clickChoose();
    await clicksSettled();
    assert.equal(await $(BANNER).isExisting(), false, 'page replies stay off by default');
    // Nothing about replies shows for a plain preview: no bar above it, no icon.
    assert.equal(await $(TOGGLE).isExisting(), false, 'an unasked page shows a replies icon');
    assert.equal(
      await $('.html-preview-toolbar').isExisting(),
      false,
      'a bar sits above the preview',
    );

    // 2. Turned on: the skill is listed, and the first click asks above the page.
    await setReplies(true);
    const afterCtx = await invoke('backend', { method: 'context', params: { threadId: id } });
    const skill = afterCtx.skills.find((entry) => entry.name === 'interactive-page');
    assert.equal(skill?.path, 'river-pilot://skills/interactive-page');
    await clickUntilBanner('the stripe never asked after enabling pageReplies');
    const stripe = await $(BANNER).getText();
    assert.ok(stripe.includes('Allow this page to interact with chat?'), stripe);
    assert.deepEqual(
      await browser.execute((selector) => {
        const banner = document.querySelector(selector);
        const frame = document.querySelector('.workspace-panel:not([hidden]) iframe.html-preview');
        const tip = banner.querySelector('[data-tooltip]')?.dataset.tooltip ?? '';
        return {
          buttons: [...banner.querySelectorAll('button')].map((button) => button.textContent),
          above: !!(
            banner.compareDocumentPosition(frame) & window.Node.DOCUMENT_POSITION_FOLLOWING
          ),
          tooltipNamesFile: tip.includes('decision.html'),
          tooltipSaysRemembered: tip.includes('remembered'),
        };
      }, BANNER),
      {
        buttons: ['Always', 'Never'],
        above: true,
        tooltipNamesFile: true,
        tooltipSaysRemembered: true,
      },
    );

    // 3. Never: the held reply is dismissed, the icon shows the page blocked, and its next clicks ask nothing and send nothing.
    await never();
    await $(BLOCKED).waitForDisplayed();
    let dismissed = await ackCount('dismissed');
    await clickChoose();
    await untilAcks('dismissed', dismissed + 1, 'a reply after Never was not dismissed');
    await clicksSettled();
    assert.equal(await $(BANNER).isExisting(), false, 'the page asked again after Never');
    assert.equal(await ackCount('sent'), 0);

    // 4. Another thread opening the SAME file asks separately, and switching back preserves Never on `id`.
    const other = randomUUID();
    await invoke('workflow', {
      threadId: other,
      operation: 'create',
      input: { title: 'Another thread', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await reloaded(async () => {
      await $(`.thread-row[data-thread="${other}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${other}"]`).waitForExist();
      await invoke('workflow', {
        threadId: other,
        operation: 'ui',
        input: { action: 'open_document', document: formPath },
      });
    });
    assert.equal(
      await $(TOGGLE).isExisting(),
      false,
      'a different thread inherited the first thread’s decision',
    );
    await clickUntilBanner('a different thread with the same file did not ask separately');
    await never();

    const switchThreadAndBack = async () => {
      await reloaded(async () => {
        await $(`.thread-row[data-thread="${other}"] .thread-select`).click();
        await $(`.thread-row.selected[data-thread="${other}"]`).waitForExist();
        await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
        await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
      });
    };

    // Return to `id`: its Never grant survived the thread switch.
    await reloaded(async () => {
      await $(`.thread-row[data-thread="${id}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${id}"]`).waitForExist();
    });
    await $(BLOCKED).waitForDisplayed();
    dismissed = await ackCount('dismissed');
    await clickChoose();
    await untilAcks('dismissed', dismissed + 1, 'Never did not survive switching threads');
    assert.equal(await $(BANNER).isExisting(), false, 'Never asked again after switching threads');

    // 5. Switch to Allowed from the header icon (1 click): icon sits beside Reveal, and clicks send with GestureGate & draft preserved.
    await $(BLOCKED).click();
    await $(ALLOWED).waitForDisplayed();
    assert.equal(await $(ALLOWED).getAttribute('aria-label'), 'Page replies allowed');
    // The answer's icon sits at the right of the document's action row, just
    // left of Reveal in Finder, the same height and centred with it.
    const placement = await browser.execute((toggle) => {
      const icon = document.querySelector(toggle);
      const reveal = document.querySelector(
        '.workspace-document-actions .workspace-file-actions [aria-label="Reveal in Finder"]',
      );
      const a = icon.getBoundingClientRect();
      const b = reveal.getBoundingClientRect();
      return {
        slot: icon.parentElement.className,
        gap: b.left - a.right,
        drift: Math.abs(a.top + a.bottom - (b.top + b.bottom)) / 2,
        heights: [a.height, b.height],
      };
    }, TOGGLE);
    assert.equal(placement.slot, 'document-file-actions');
    assert.ok(
      placement.gap >= 0 && placement.gap <= 8,
      `the icon is ${placement.gap}px from Reveal`,
    );
    assert.ok(placement.drift <= 1, `the icon is ${placement.drift}px off Reveal's centre`);
    assert.equal(
      placement.heights[0],
      placement.heights[1],
      'the icon and Reveal differ in height',
    );

    let sent = await ackCount('sent');
    await clickChoose(); // 1 sent this minute
    await untilAcks('sent', sent + 1, 'an allowed click did not send');
    await clicksSettled();
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          [...document.querySelectorAll('.message.user')].some(
            (message) =>
              message.getClientRects().length > 0 &&
              message.querySelector('.page-reply-reference')?.textContent.trim() ===
                'From decision.html' &&
              message.textContent.includes('Use SQLite'),
          ),
        ),
      { timeoutMsg: 'no visible From decision.html reply with the sent text' },
    );
    assert.equal(
      await browser.execute(() =>
        [...document.querySelectorAll('.message.user')].some((message) =>
          /Second from one click|Timer after click|Unsolicited/.test(message.textContent),
        ),
      ),
      false,
      'a second message, a timer message, or the load-time post reached the thread',
    );
    assert.equal(
      await composer.getValue(),
      'Keep my unsent draft',
      'sending a page reply preserves the composer draft',
    );

    // 6. After Always, each click sends one reply at once.
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'a second allowed click did not send'); // 2
    await clicksSettled();
    assert.equal(await ackCount('sent'), sent + 1, 'one click sent more than one reply');
    assert.equal(await $(BANNER).isExisting(), false, 'an allowed click asked again');

    // 7. The icon switches the page to blocked: its next click is ignored, asking
    // nothing; switched back, the next click sends at once.
    await $(ALLOWED).click();
    await $(BLOCKED).waitForDisplayed();
    dismissed = await ackCount('dismissed');
    await clickChoose();
    await untilAcks('dismissed', dismissed + 1, 'a click while blocked was not dismissed');
    assert.equal(await $(BANNER).isExisting(), false, 'a blocked page asked');
    await $(BLOCKED).click();
    await $(ALLOWED).waitForDisplayed();
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'a click once allowed again did not send'); // 3
    assert.equal(await $(BANNER).isExisting(), false, 'allowing again asked');

    // 8. Switching threads and back keeps Always alive on `id`.
    await switchThreadAndBack();
    await $(ALLOWED).waitForDisplayed();
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'Always did not survive switching threads'); // 4
    assert.equal(await $(BANNER).isExisting(), false, 'Always asked again after switching threads');

    // 9. The rate limit holds, and says so above the page instead of dropping the click quietly.
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'the fifth reply did not send'); // 5
    await clickChoose();
    await untilAcks('limited', 1, 'a click past the rate limit was not refused');
    await $(NOTICE).waitForDisplayed();
    assert.ok((await $(NOTICE).getText()).includes('5 replies in the last minute'));
    assert.equal(await ackCount('sent'), sent + 1, 'a click past the rate limit sent');

    // 10. Real window reload preserves Always from localStorage, and toggling to Blocked persists across reload too.
    await refreshWindow(id);
    await $(ALLOWED).waitForDisplayed();
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'Always did not survive window reload');
    assert.equal(await $(BANNER).isExisting(), false, 'Always asked again after window reload');

    // Toggle to Blocked from the header icon and reload: stays Blocked.
    await $(ALLOWED).click();
    await $(BLOCKED).waitForDisplayed();
    await refreshWindow(id);
    await $(BLOCKED).waitForDisplayed();
    dismissed = await ackCount('dismissed');
    await clickChoose();
    await untilAcks('dismissed', dismissed + 1, 'Blocked toggle did not persist across reload');
    assert.equal(await $(BANNER).isExisting(), false, 'Blocked asked after reload');

    // 11. Global pageReplies OFF blocks replies immediately and hides the icon; re-enabling restores dormant grants.
    await $(BLOCKED).click();
    await $(ALLOWED).waitForDisplayed();
    await setReplies(false);
    await $(ALLOWED).waitForExist({ reverse: true });
    sent = await ackCount('sent');
    await clickChoose();
    await clicksSettled();
    assert.equal(await $(BANNER).isExisting(), false, 'asked while global pageReplies was off');
    assert.equal(await ackCount('sent'), sent, 'sent while global pageReplies was off');
    await setReplies(true);
    await $(ALLOWED).waitForDisplayed();
    await clickChoose();
    await untilAcks('sent', sent + 1, 'dormant Always grant did not resume after re-enabling');

    // 12. Editing a file on disk (new sha256) and editing+reverting in Editor keeps Always,
    //     and each sent reply attaches the live sha256 of the bytes currently shown.
    const editPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'edited.html');
    const editV1 = formPage('Before the edit');
    const editV2 = formPage('After the edit');
    await writeFile(editPath, editV1);
    await reloaded(() =>
      invoke('workflow', {
        threadId: id,
        operation: 'ui',
        input: { action: 'open_document', document: editPath },
      }),
    );
    await clickUntilBanner('fresh file edited.html did not ask on first reply');
    await always();
    await browser.waitUntil(
      async () => {
        const page = await invoke('transcript_page', { threadId: id });
        return page.items.some(
          (item) =>
            item.message?.page?.path === editPath &&
            item.message?.page?.sha256 === sha256Hex(editV1),
        );
      },
      { timeoutMsg: 'v1 reply did not record v1 sha256' },
    );

    // Edit on disk -> new sha256: grant survives, next click sends without banner carrying v2's sha256!
    await reloaded(() => writeFile(editPath, editV2));
    await $(ALLOWED).waitForDisplayed();
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'Always did not survive file edit on disk');
    assert.equal(await $(BANNER).isExisting(), false, 'edited file asked again');
    await browser.waitUntil(
      async () => {
        const page = await invoke('transcript_page', { threadId: id });
        return page.items.some(
          (item) =>
            item.message?.page?.path === editPath &&
            item.message?.page?.sha256 === sha256Hex(editV2),
        );
      },
      { timeoutMsg: 'v2 reply did not carry the new live sha256' },
    );

    // Edit and revert while hidden in Editor: Always STILL survives.
    const view = $('[aria-label="Document view"]');
    await view.$('button=Editor').click();
    const source = $('.workspace-panel:not([hidden]) .cm-content');
    await source.waitForDisplayed();
    await writeFile(editPath, formPage('Changed while hidden'));
    await browser.waitUntil(async () => (await source.getText()).includes('Changed while hidden'), {
      timeoutMsg: 'the editor never saw the change',
    });
    await writeFile(editPath, editV2);
    await browser.waitUntil(async () => (await source.getText()).includes('After the edit'), {
      timeoutMsg: 'the editor never saw the revert',
    });
    await reloaded(() => view.$('button=Preview').click());
    await $(ALLOWED).waitForDisplayed();
    sent = await ackCount('sent');
    await clickChoose();
    await untilAcks('sent', sent + 1, 'Always did not survive edit+revert while hidden in Editor');
    assert.equal(await $(BANNER).isExisting(), false, 'reverted file asked again');
  });
});
