import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { URL } from 'node:url';
import { randomUUID } from 'node:crypto';
import { copyFile, mkdir, rm, stat, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';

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

/** What the page holds for the first image at `selector`. Runs in the page. */
function imageState(selector) {
  const images = document.querySelectorAll(selector);
  const image = images[0];
  if (!image) return { matches: 0 };
  // Numbers each element looked at, so an image replaced between two looks shows as another.
  const numbers = (window.riverPilotTestImageNumbers ??= new WeakMap());
  if (!numbers.has(image)) {
    window.riverPilotTestImagesNumbered = (window.riverPilotTestImagesNumbered ?? 0) + 1;
    numbers.set(image, window.riverPilotTestImagesNumbered);
  }
  const frame = image.closest('.image-frame');
  return {
    matches: images.length,
    element: numbers.get(image),
    complete: image.complete,
    naturalWidth: image.naturalWidth,
    naturalHeight: image.naturalHeight,
    source: `${image.currentSrc.slice(0, 32)} (${image.currentSrc.length} characters)`,
    box: `${image.clientWidth}x${image.clientHeight}`,
    sized: frame ? frame.hasAttribute('data-sized') : null,
  };
}

/**
 * Waits for the image at `selector` to be read and to have a size. A failure says what each look
 * found, since this check has stayed false while the failure screenshot showed the image drawn.
 */
async function decoded(selector) {
  const looks = [];
  try {
    await browser.waitUntil(async () => {
      const look = JSON.stringify(await browser.execute(imageState, selector));
      const last = looks.at(-1);
      if (last?.look === look) last.times += 1;
      else looks.push({ look, times: 1 });
      const { complete, naturalWidth } = JSON.parse(look);
      return complete === true && naturalWidth > 0;
    });
  } catch (error) {
    const found = looks.map(({ look, times }) => `${times} x ${look}`).join(', then ');
    throw new Error(`Image did not decode: ${selector} (${error.message}). Looks: ${found}`, {
      cause: error,
    });
  }
}

async function screenshot(path) {
  await browser.execute(() =>
    document.getAnimations().forEach((animation) => {
      if (animation.effect?.getTiming().iterations !== Infinity) animation.finish();
    }),
  );
  await browser.saveScreenshot(path);
}

/**
 * GTK's own input, delivered to the web view as a device's is
 * (`test_gdk_input`), so WebKitGTK reads it as it reads a mouse's or a
 * touchpad's: a notched wheel pans the enlarged image and zooms it only with
 * Ctrl, as in other Linux image viewers; a two-finger scroll pans; and a
 * touchpad pinch, which the host takes from WebKit (`pinch.rs`), zooms it
 * around the pointer while the window itself never magnifies. Each holds
 * under the window's own zoom and under a larger desktop font DPI, by which
 * WebKitGTK also scales the page.
 */
async function nativeLinuxInput(view, viewUntil) {
  await browser.execute(() => {
    window.__wheels = [];
    window.addEventListener('wheel', ({ deltaY, ctrlKey, clientX, clientY }) =>
      window.__wheels.push({ deltaY, ctrlKey, clientX, clientY }),
    );
  });
  /** A point across the viewer, in CSS pixels, with the page's width to read them by. */
  const point = (across) =>
    browser.execute((across) => {
      const box = document.querySelector('.image-lightbox .zoom-viewer').getBoundingClientRect();
      return {
        x: box.left + box.width * across,
        y: box.top + box.height / 2,
        width: window.innerWidth,
      };
    }, across);
  const send = (input) => invoke('test_gdk_input', { input });
  const wheels = () => browser.execute(() => window.__wheels);
  /** Sends a wheel, then checks WebKit put it where it was sent. */
  const turn = async (input) => {
    const count = (await wheels()).length;
    await send({ kind: 'wheel', ...input });
    await browser.waitUntil(async () => (await wheels()).length > count, {
      timeoutMsg: `WebKitGTK never reported ${JSON.stringify(input)}`,
    });
    const reported = (await wheels()).at(-1);
    assert.ok(
      Math.abs(reported.clientX - input.x) < 1.5 && Math.abs(reported.clientY - input.y) < 1.5,
      `the wheel sent to ${input.x},${input.y} reached ${reported.clientX},${reported.clientY}`,
    );
    return reported;
  };
  /** Where, across the image, a point of the window falls. */
  const across = (at, shown) => (at.x - shown.image.left) / shown.image.width;
  const magnified = () => browser.execute(() => window.visualViewport.scale);
  const pinch = async (at, scales) => {
    await send({ kind: 'pinch', phase: 'begin', scale: 1, ...at });
    for (const scale of scales) await send({ kind: 'pinch', phase: 'update', scale, ...at });
    await send({ kind: 'pinch', phase: 'end', scale: scales.at(-1), ...at });
  };
  /** Pinches toward 1.5x, or away to 0.8x, and checks it zoomed around the pointer. */
  const pinchesAround = async (at, zoomIn) => {
    const before = await view();
    const under = across(at, before);
    await pinch(at, zoomIn ? [1.2, 1.5] : [0.9, 0.8]);
    const after = await viewUntil((shown) =>
      zoomIn ? shown.percent >= before.percent * 1.45 : shown.percent <= before.percent * 0.82,
    );
    assert.ok(
      zoomIn ? after.percent <= before.percent * 1.55 : after.percent >= before.percent * 0.78,
      `pinched from ${before.percent}% to ${after.percent}%`,
    );
    assert.ok(Math.abs(across(at, after) - under) < 0.01, 'the pinch missed the pointer');
    assert.equal(await magnified(), 1, 'the pinch magnified the window');
    return after;
  };
  /** Waits for the viewer to measure its pane again after the page's scale changed. */
  const remeasured = async (done) => {
    await viewUntil(done);
    await browser.executeAsync((done) =>
      window.requestAnimationFrame(() => window.requestAnimationFrame(() => done())),
    );
  };

  await $('.image-lightbox [aria-label="Actual size"]').click();
  const actual = await viewUntil((shown) => shown.percent === 100 && !shown.fitted);
  const middle = await point(1 / 2);
  const notch = await turn({ dy: 1, smooth: false, ctrl: false, ...middle });
  const turned = await viewUntil((shown) => shown.image.top < actual.image.top - 10);
  assert.equal(turned.percent, 100, `a notched wheel (${notch.deltaY}) without Ctrl zoomed`);
  await turn({ dy: 2.5, smooth: true, ctrl: false, ...middle });
  const scrolled = await viewUntil((shown) => shown.image.top < turned.image.top - 1);
  assert.equal(scrolled.percent, 100, 'a two-finger scroll changed the zoom');
  const third = await point(1 / 3);
  const ratio = across(third, scrolled);
  const held = await turn({ dy: -1, smooth: false, ctrl: true, ...third });
  assert.equal(held.ctrlKey, true);
  const zoomed = await viewUntil((shown) => shown.percent > 100);
  assert.ok(
    Math.abs(across(third, zoomed) - ratio) < 0.01,
    'Ctrl and a notched wheel did not zoom around the pointer',
  );

  const pinched = await pinchesAround(await point(2 / 3), true);
  // Over the rest of the window a pinch does nothing, as on macOS.
  const corner = { x: 8, y: 8, width: middle.width };
  await pinch(corner, [2]);
  await turn({ dy: 1, smooth: false, ctrl: false, ...corner });
  assert.equal(await magnified(), 1, 'a pinch outside the image magnified the window');
  assert.equal((await view()).percent, pinched.percent);

  // Under the window's own zoom.
  const zoomTo = (level) =>
    browser.executeAsync(
      (level, done) => window.__TAURI__.webview.getCurrentWebview().setZoom(level).then(done, done),
      level,
    );
  await zoomTo(1.25);
  try {
    await remeasured((shown) => shown.viewer.width < pinched.viewer.width * 0.9);
    await turn({ dy: 1, smooth: false, ctrl: false, ...(await point(1 / 2)) });
    await pinchesAround(await point(1 / 4), false);
  } finally {
    await zoomTo(1);
  }
  await remeasured((shown) => Math.abs(shown.viewer.width - pinched.viewer.width) < 1);

  // Under a larger desktop font DPI, which WebKitGTK scales the whole page by.
  await send({ kind: 'fontDpi', dpi: 120 });
  try {
    await remeasured((shown) => shown.viewer.width < pinched.viewer.width * 0.9);
    const scaled = await point(1 / 2);
    assert.ok(scaled.width < middle.width * 0.9, `the page stayed ${scaled.width} wide`);
    await turn({ dy: 1, smooth: false, ctrl: false, ...scaled });
    await pinchesAround(await point(3 / 4), true);
  } finally {
    await send({ kind: 'fontDpi', dpi: 96 });
  }
  await remeasured((shown) => Math.abs(shown.viewer.width - pinched.viewer.width) < 1);
  assert.equal((await point(1 / 2)).width, middle.width);
}

describe('Image previews', () => {
  it('folds a viewed image into its work, showing the copy the model saw when expanded', async () => {
    const cwd = process.env.RIVER_PILOT_TEST_WORKSPACE;
    await mkdir(join(cwd, 'viewed'), { recursive: true });
    const source = join(cwd, 'viewed', 'chart.png');
    const kept = join(cwd, 'viewed', 'kept.png');
    await copyFile(new URL('../icon.png', import.meta.url), source);
    await copyFile(source, kept);
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Viewed images', cwd },
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $(`.thread-row[data-thread="${threadId}"].selected`).waitForDisplayed();
    // Below the next scenario's rows, whose cursor must keep moving forward.
    let seq = 1e11;
    const put = (id, body) => {
      seq += 1;
      return invoke('plugin:event|emit', {
        event: 'river-pilot-rows',
        payload: {
          entries: [
            {
              seq,
              tbl: 'items',
              key: JSON.stringify([threadId, id]),
              thread: threadId,
              row: {
                thread_id: threadId,
                id,
                seq,
                body: { id, threadId, state: 'complete', at: new Date().toISOString(), ...body },
              },
            },
          ],
          through: seq,
        },
      });
    };
    await put('view', {
      kind: 'tool',
      text: '',
      tool: {
        name: 'view_image',
        arguments: { path: 'viewed/chart.png' },
        output: `Image ${source} attached to the next message.`,
      },
      attachments: [{ path: kept, name: 'kept.png', mediaType: 'image/png' }],
    });
    // The copy River Pilot kept is what renders, so the source can go away.
    await rm(source);
    // A record from before copies were kept says so rather than showing
    // whatever its source holds now.
    await put('view-legacy', {
      kind: 'tool',
      text: '',
      tool: {
        name: 'view_image',
        arguments: { path: 'viewed/kept.png' },
        output: `Image ${kept} attached to the next message.`,
      },
    });
    await put('view-reply', { kind: 'assistant', text: 'The chart trends up.' });
    await $('#message-view-reply').waitForDisplayed();
    // Looking is work: both views fold with it, and no picture shows.
    const work = $('.work-block[data-scroll-items="view view-legacy"]');
    await work.waitForExist();
    assert.equal(await $('#message-view').isExisting(), false);
    assert.equal((await $$('.tool-image')).length, 0);

    await work.$('summary').click();
    const group = work.$('.tool-group');
    await group.waitForDisplayed();
    await group.$('summary').click();
    const view = group.$('[data-call-id="view"]');
    await view.waitForDisplayed();
    assert.match(await view.$('summary').getText(), /^Read\s*chart\.png$/);
    assert.equal((await $$('.tool-image')).length, 0);
    await view.$('summary').click();
    await decoded('[data-call-id="view"] .tool-image .image-thumbnail img');
    assert.equal(
      await $('[data-call-id="view"] .tool-image .image-thumbnail img').getAttribute('alt'),
      'chart.png',
    );
    const legacy = group.$('[data-call-id="view-legacy"]');
    await legacy.$('summary').click();
    await legacy.$('.tool-image .image-unavailable').waitForDisplayed();
    assert.match(await legacy.$('.tool-image .image-unavailable').getText(), /kept\.png/);
    assert.equal(await legacy.$('img').isExisting(), false);
    await screenshot('test-results/images-viewed.png');
  });

  it('renders local PNG/JPEG inline, enlarges accessibly, and opens file chips as images', async () => {
    const cwd = process.env.RIVER_PILOT_TEST_WORKSPACE;
    await mkdir(join(cwd, 'screenshots'), { recursive: true });
    await copyFile(
      new URL('../icon.png', import.meta.url),
      join(cwd, 'screenshots', 'preview.png'),
    );
    const threadId = randomUUID();
    await invoke('workflow', {
      threadId,
      operation: 'create',
      input: { title: 'Image previews', cwd },
    });
    await seedThreadOnReload(threadId);
    await browser.refresh();
    await $(`.thread-row[data-thread="${threadId}"].selected`).waitForDisplayed();
    await $('.composer').waitForDisplayed();
    let seq = 1e12;
    const rows = (entries) => {
      seq += 1;
      return invoke('plugin:event|emit', {
        event: 'river-pilot-rows',
        payload: { entries: entries.map((entry) => ({ seq, ...entry })), through: seq },
      });
    };
    const put = async (id, text, properties = {}) =>
      rows([
        {
          tbl: 'items',
          key: JSON.stringify([threadId, id]),
          thread: threadId,
          row: {
            thread_id: threadId,
            id,
            seq,
            body: {
              id,
              threadId,
              kind: 'assistant',
              state: 'complete',
              at: new Date().toISOString(),
              text,
              ...properties,
            },
          },
        },
      ]);
    const attachments = [
      {
        path: join(cwd, 'screenshots', 'preview.png'),
        name: 'preview.png',
        mediaType: 'image/png',
      },
    ];
    await put('user-image', 'Inspect this image', { kind: 'user', attachments });
    const queued = {
      id: 'queued-image',
      threadId,
      prompt: 'Inspect this next',
      state: 'queued',
      steer: true,
      skills: [],
      attachments,
    };
    await rows([
      {
        tbl: 'queued_messages',
        key: queued.id,
        thread: threadId,
        row: { id: queued.id, thread_id: threadId, body: queued },
      },
    ]);
    // A message's picture shows as a small thumbnail, named for its file.
    for (const selector of ['.messages .message.user', '.pending-submission']) {
      const image = `${selector} .message-attachments .image-preview-attachment img`;
      await decoded(image);
      assert.equal(await $(image).getAttribute('alt'), 'preview.png');
      const { height } = await $(image).getSize();
      assert.ok(height > 0 && height <= 120, `the thumbnail is small: ${height}px`);
    }
    await screenshot('test-results/user-image-attachments.png');
    await rows([{ tbl: 'queued_messages', key: 'queued-image', thread: threadId, row: null }]);
    await put(
      'png-preview',
      '![River Pilot screenshot](screenshots/preview.png)\n\n[View full-window screenshot](screenshots/preview.png)',
    );
    await decoded('#message-png-preview .image-thumbnail img');
    const thumbnail = $('#message-png-preview .image-thumbnail');
    assert.match(await thumbnail.getAttribute('aria-label'), /Enlarge/);
    const geometry = await browser.execute(() => {
      const button = document.querySelector('#message-png-preview .image-thumbnail');
      const image = button.querySelector('img');
      return {
        width: image.clientWidth,
        height: image.clientHeight,
        parent: button.parentElement.clientWidth,
      };
    });
    assert.ok(geometry.width > 0 && geometry.width <= geometry.parent && geometry.height <= 360);
    await screenshot('test-results/images-inline.png');
    await thumbnail.click();
    await $('.image-lightbox[open]').waitForDisplayed();
    await decoded('.image-lightbox img');
    const modal = await browser.execute(() => {
      const dialog = document.querySelector('.image-lightbox');
      const inline = document.querySelector('#message-png-preview .image-thumbnail img');
      const image = dialog.querySelector('img');
      const pane = inline.closest('.thread-pane').getBoundingClientRect();
      const box = dialog.getBoundingClientRect();
      return {
        modal: dialog.matches(':modal'),
        focused: dialog.contains(document.activeElement),
        larger: image.clientHeight > inline.clientHeight,
        insidePane:
          box.left >= pane.left &&
          box.right <= pane.right &&
          box.top >= pane.top &&
          box.bottom <= pane.bottom,
      };
    });
    assert.deepEqual(modal, { modal: true, focused: true, larger: true, insidePane: true });
    // It opens fitted, then zooms around the pointer and pans, laid out at the scale it reads.
    const view = () =>
      browser.execute(() => {
        const dialog = document.querySelector('.image-lightbox');
        const viewer = dialog.querySelector('.zoom-viewer');
        const image = viewer.querySelector('img');
        return {
          placed: image.hasAttribute('data-placed'),
          percent: Number.parseInt(dialog.querySelector('.zoom-percent').textContent, 10),
          fitted: dialog.querySelector('[title^="Fit"]').getAttribute('aria-pressed') === 'true',
          viewer: viewer.getBoundingClientRect().toJSON(),
          image: image.getBoundingClientRect().toJSON(),
          naturalWidth: image.naturalWidth,
        };
      });
    const settled = (shown) =>
      Math.abs((shown.image.width / shown.naturalWidth) * 100 - shown.percent) <= 1;
    const viewUntil = async (done) => {
      let shown;
      await browser
        .waitUntil(async () => {
          shown = await view();
          return shown.placed && settled(shown) && done(shown);
        })
        .catch(() => {
          throw new Error(`the enlarged image never got there: ${JSON.stringify(shown)}`);
        });
      return shown;
    };
    const fitted = await viewUntil((shown) => shown.fitted);
    assert.ok(fitted.image.width <= fitted.viewer.width + 1);
    assert.ok(fitted.image.height <= fitted.viewer.height + 1);
    assert.ok(fitted.percent < 100, 'the 1254 px image was expected to be larger than its pane');
    await $('.image-lightbox [aria-label="Actual size"]').click();
    const actual = await viewUntil((shown) => shown.percent === 100 && !shown.fitted);
    // The WebKit driver sends no wheel, so the events are made here, as WKWebView
    // reports them: a turn of a mouse wheel is a fraction of a 40 px line, a
    // two-finger scroll whole pixels.
    const wheel = (init, across) =>
      browser.execute(
        (init, across) => {
          const viewer = document.querySelector('.image-lightbox .zoom-viewer');
          const box = viewer.getBoundingClientRect();
          const at = { clientX: box.left + box.width * across, clientY: box.top + box.height / 2 };
          const before = viewer.querySelector('img').getBoundingClientRect();
          const event = new window.WheelEvent('wheel', {
            bubbles: true,
            cancelable: true,
            ...init,
            ...at,
          });
          viewer.dispatchEvent(event);
          return {
            at,
            ratio: (at.clientX - before.left) / before.width,
            taken: event.defaultPrevented,
          };
        },
        init,
        across,
      );
    const turned = await wheel({ deltaY: -10 * 4.000244140625 }, 1 / 3);
    assert.equal(turned.taken, true, 'a wheel over the enlarged image was left to the page');
    const zoomed = await viewUntil((shown) => shown.percent > 140);
    assert.ok(
      Math.abs((turned.at.clientX - zoomed.image.left) / zoomed.image.width - turned.ratio) < 0.01,
      'the mouse wheel did not zoom around the pointer',
    );
    await wheel({ deltaX: 40, deltaY: 30 }, 1 / 2);
    const panned = await viewUntil((shown) => shown.image.left < zoomed.image.left - 30);
    assert.equal(panned.percent, zoomed.percent, 'a two-finger scroll changed the zoom');
    assert.ok(panned.image.top < zoomed.image.top - 20);
    // As WebKitGTK reports a Linux wheel: whole pixels, which pan unless Ctrl is held,
    // and then zoom around the pointer.
    const scrolled = await wheel({ deltaY: 53 }, 1 / 2);
    assert.equal(scrolled.taken, true);
    const linuxPanned = await viewUntil((shown) => shown.image.top < panned.image.top - 20);
    assert.equal(linuxPanned.percent, panned.percent, 'a plain Linux wheel changed the zoom');
    const pressed = await wheel({ deltaY: -53, ctrlKey: true }, 2 / 3);
    assert.equal(pressed.taken, true, 'Ctrl and the wheel were left to the page');
    const linuxZoomed = await viewUntil((shown) => shown.percent > linuxPanned.percent);
    assert.ok(
      Math.abs(
        (pressed.at.clientX - linuxZoomed.image.left) / linuxZoomed.image.width - pressed.ratio,
      ) < 0.01,
      'Ctrl and the wheel did not zoom around the pointer',
    );
    if (process.platform === 'linux') await nativeLinuxInput(view, viewUntil);
    await $('.image-lightbox [title^="Fit"]').click();
    const again = await viewUntil((shown) => shown.fitted);
    assert.equal(again.percent, fitted.percent);
    assert.ok(actual.image.width > again.image.width);
    await screenshot('test-results/images-enlarged.png');
    // Copy draws the shown image at its own size; Save writes the file's own bytes.
    // Under test both stay in memory: no clipboard or dialog is touched.
    const { size } = await stat(join(cwd, 'screenshots', 'preview.png'));
    await $('.image-lightbox').$('button=Copy').click();
    await browser.waitUntil(() => browser.execute(() => !!window.__riverPilotClipboardImage), {
      timeoutMsg: 'the image was never copied',
    });
    assert.deepEqual(await browser.execute(() => window.__riverPilotClipboardImage), {
      width: 1254,
      height: 1254,
    });
    await $('.image-lightbox').$('button=Save…').click();
    await browser.waitUntil(() => browser.execute(() => !!window.__riverPilotSaved?.length), {
      timeoutMsg: 'the image was never saved',
    });
    assert.deepEqual(await browser.execute(() => window.__riverPilotSaved), [
      { name: 'preview.png', bytes: size },
    ]);
    // The file goes to the system's app for it; the request is caught here,
    // so no app is launched.
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('open_image_file', 'ipc');
      window.openedImageFiles = [];
      window.fetch = (input, options) => {
        if (input === url) {
          window.openedImageFiles.push(JSON.parse(options.body));
          return Promise.resolve(
            new window.Response('null', {
              headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
            }),
          );
        }
        return original(input, options);
      };
    });
    await $('.image-lightbox').$('button=Open file').click();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.openedImageFiles)).length === 1,
    );
    const [opened] = await browser.execute(() => window.openedImageFiles);
    assert.equal(opened.path, 'screenshots/preview.png');
    assert.equal(opened.cwd, cwd);
    assert.equal(await $('.image-lightbox[open]').isDisplayed(), true);
    await browser.keys('Escape');
    await $('.image-lightbox').waitForExist({ reverse: true });
    assert.equal(await thumbnail.isFocused(), true);
    assert.equal(await thumbnail.getTagName(), 'button');
    assert.equal(await thumbnail.getAttribute('type'), 'button');
    await thumbnail.click();
    await $('.image-lightbox[open]').waitForDisplayed();
    await $('[aria-label="Close image preview"]').click();
    const chip = $('#message-png-preview a.file-reference');
    assert.equal(await chip.$('svg').isExisting(), true);
    await chip.click();
    await decoded('.workspace-panel:not([hidden]) .image-preview-document img');
    assert.equal(await $('.workspace-panel:not([hidden]) .file-unavailable').isExisting(), false);
    await screenshot('test-results/images-workspace.png');

    for (const [index, [text, path]] of [
      [`\`${cwd}\``, cwd],
      ['`./screenshots`', join(cwd, 'screenshots')],
      ['[screenshots](screenshots)', join(cwd, 'screenshots')],
    ].entries()) {
      const id = `path-chip-${index}`;
      await put(id, text);
      const pathChip = $(`#message-${id} a.file-reference`);
      await pathChip.waitForDisplayed();
      await browser.execute(() => {
        window.__riverPilotClipboard = undefined;
      });
      await pathChip.click();
      await browser.waitUntil(async () =>
        browser.execute(
          (path) =>
            window.__riverPilotClipboard === path &&
            document.querySelector('.toast')?.textContent === 'Copied',
          path,
        ),
      );
      assert.doesNotMatch(await pathChip.getText(), /not found/);
      assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
      assert.equal(await $(`#message-${id} [role="alert"]`).isExisting(), false);
      assert.equal(
        await $('.workspace-panel:not([hidden]) .image-preview-document').isExisting(),
        true,
      );
    }

    // A path that is nowhere is not copied: the thread's agent hears where it was looked for,
    // and nothing shows in the window. The report is caught here, so no agent wakes.
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('act', 'ipc');
      window.reportedErrors = [];
      window.fetch = (input, options) => {
        const action = input === url ? JSON.parse(options.body).action : undefined;
        if (action?.action !== 'report_error') return original(input, options);
        window.reportedErrors.push(action);
        return Promise.resolve(
          new window.Response('{"sent":true}', {
            headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
          }),
        );
      };
    });
    await put('path-chip-missing', '[missing](missing-directory)');
    const missingChip = $('#message-path-chip-missing a.file-reference');
    await missingChip.waitForDisplayed();
    await browser.execute(() => {
      window.__riverPilotClipboard = 'untouched';
    });
    await missingChip.click();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.reportedErrors)).length === 1,
    );
    const [reported] = await browser.execute(() => window.reportedErrors);
    assert.equal(reported.id, threadId);
    assert.ok(reported.error.includes(join(cwd, 'missing-directory')), reported.error);
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), 'untouched');
    assert.doesNotMatch(await missingChip.getText(), /not found/);
    assert.equal(await $('[aria-label="Reported error"]').isExisting(), false);
    assert.equal(await $('#message-path-chip-missing [role="alert"]').isExisting(), false);

    const jpeg = await browser.execute(() => {
      const source = document.querySelector('#message-png-preview .image-thumbnail img');
      const canvas = document.createElement('canvas');
      canvas.width = source.naturalWidth;
      canvas.height = source.naturalHeight;
      const context = canvas.getContext('2d');
      context.fillStyle = '#ffffff';
      context.fillRect(0, 0, canvas.width, canvas.height);
      context.drawImage(source, 0, 0);
      return canvas.toDataURL('image/jpeg').split(',')[1];
    });
    const jpegPath = join(cwd, 'screenshots', 'full window 日本語.jpeg');
    await writeFile(jpegPath, Buffer.from(jpeg, 'base64'));
    const encoded = 'screenshots/full%20window%20%E6%97%A5%E6%9C%AC%E8%AA%9E.jpeg';
    await put(
      'jpeg-preview',
      `![JPEG screenshot](${encoded})\n\n[Open JPEG](file://${encodeURI(jpegPath)})`,
    );
    await decoded('#message-jpeg-preview .image-thumbnail img');
    await $('#message-jpeg-preview a.file-reference').click();
    await browser.waitUntil(async () =>
      (await $('.workspace-panel:not([hidden]) img').getAttribute('src')).startsWith(
        'data:image/jpeg;',
      ),
    );
    await decoded('.workspace-panel:not([hidden]) .image-preview-document img');
    const saved = await browser.execute(
      (id) => JSON.parse(window.localStorage.getItem(`river-pilot-workspace-${id}`)),
      threadId,
    );
    assert.equal(saved.tabs.filter((tab) => tab.kind === 'image').length, 2);
    const origin = await browser.execute(() => window.performance.timeOrigin);
    await browser.refresh();
    await browser.waitUntil(
      async () => (await browser.execute(() => window.performance.timeOrigin)) !== origin,
    );
    await $(`.thread-row[data-thread="${threadId}"].selected`).waitForDisplayed();
    await decoded('.workspace-panel:not([hidden]) .image-preview-document img');
    const svgPath = join(cwd, 'screenshots', 'chart.svg');
    await writeFile(
      svgPath,
      '<?xml version="1.0" encoding="UTF-8"?>\n<!-- chart -->\n<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 60" width="120" height="60"><rect width="120" height="60" fill="#fff"/><polyline points="10,50 40,20 70,35 110,10" fill="none" stroke="#1a73e8" stroke-width="4"/></svg>\n',
    );
    await put('svg-preview', '![Chart](screenshots/chart.svg)');
    await decoded('#message-svg-preview .image-thumbnail img');
    assert.ok(
      (await $('#message-svg-preview .image-thumbnail img').getAttribute('src')).startsWith(
        'data:image/svg+xml;',
      ),
    );
    // A picture shorter than the frame, small or wide, leaves no band beneath it.
    const shorter = [
      ['sheet', 'Wide sheet', '1600', '400'],
      ['strip', 'Status strip of the nightly build', '100', '20'],
    ];
    const frameHeights = (id) =>
      browser.execute((id) => {
        const frame = document.querySelector(`#message-${id} .image-frame`);
        const height = (element) => element.getBoundingClientRect().height;
        return { frame: height(frame), picture: height(frame.querySelector('.image-thumbnail')) };
      }, id);
    for (const [name, alt, width, height] of shorter) {
      await writeFile(
        join(cwd, 'screenshots', `${name}.svg`),
        `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}"><rect width="${width}" height="${height}" fill="#2f7d32"/></svg>\n`,
      );
      await put(`${name}-preview`, `![${alt}](screenshots/${name}.svg)`);
      await decoded(`#message-${name}-preview .image-thumbnail img`);
    }
    for (const id of ['svg-preview', 'sheet-preview', 'strip-preview']) {
      await browser.waitUntil(
        async () => {
          const { frame, picture } = await frameHeights(id);
          return picture > 0 && picture < 239 && Math.abs(frame - picture) < 1;
        },
        {
          timeoutMsg: `${id} leaves a band under its picture: ${JSON.stringify(await frameHeights(id))}`,
        },
      );
    }
    // Shown a second time, each has that height from the moment its message appears: while it
    // is read, under a label longer than the picture is wide, and once it shows.
    for (const [name, alt] of shorter) {
      await browser.execute((id) => {
        const seen = (window.__frameHeightsSeen = []);
        window.__frameHeightsObserver?.disconnect();
        window.__frameHeightsObserver = new window.MutationObserver(() => {
          const frame = document.querySelector(`#message-${id} .image-frame`);
          const height = frame?.getBoundingClientRect().height;
          if (height) seen.push(height);
        });
        window.__frameHeightsObserver.observe(document.body, {
          subtree: true,
          childList: true,
          attributes: true,
        });
      }, `${name}-again`);
      await put(`${name}-again`, `![${alt} again](screenshots/${name}.svg)`);
      await decoded(`#message-${name}-again .image-thumbnail img`);
      const first = (await frameHeights(`${name}-preview`)).frame;
      const now = (await frameHeights(`${name}-again`)).frame;
      const seen = await browser.execute(() => {
        window.__frameHeightsObserver.disconnect();
        return window.__frameHeightsSeen;
      });
      assert.ok(
        seen.length > 0 && [...seen, now].every((height) => Math.abs(height - first) < 1),
        `${name}'s frame changed height as it loaded again: ${JSON.stringify({ first, seen, now })}`,
      );
    }
    await screenshot('test-results/images-wide.png');
    const viewed = join(cwd, 'screenshots', 'preview.png');
    await put('viewed-image', '', {
      kind: 'tool',
      tool: {
        name: 'view_image',
        arguments: { path: 'screenshots/preview.png' },
        output: `Image ${viewed} attached to the next message.`,
      },
      attachments: [{ path: viewed, name: 'preview.png', mediaType: 'image/png' }],
    });
    await $('.work-block[data-scroll-items~="viewed-image"]').waitForExist();
    await put('missing-preview', '![Missing screenshot](screenshots/missing.png)');
    await $('#message-missing-preview').waitForExist();
    await $('#message-missing-preview .image-error').waitForExist();
    await screenshot('test-results/images-missing.png');
    await $('#message-missing-preview .image-error').scrollIntoView();
    await $('#message-missing-preview .image-error').waitForDisplayed();
    assert.match(await $('#message-missing-preview .image-error').getText(), /missing\.png/);

    // An enlarged image steps through the thread's images with the arrow
    // keys, in transcript order, in the same lightbox. The image open in the
    // workspace pane, the one that failed to load and the one the agent only
    // viewed are not among them; the messages from before the reload are gone.
    await put('two-images', `![Second PNG](screenshots/preview.png)\n\n![Second JPEG](${encoded})`);
    await decoded('#message-two-images .image-thumbnail img[alt="Second JPEG"]');
    const opener = $('#message-svg-preview .image-thumbnail');
    await opener.scrollIntoView();
    await opener.click();
    await $('.image-lightbox[open]').waitForDisplayed();
    // A mark on the dialog survives only if the same lightbox stays open.
    await browser.execute(() => {
      document.querySelector('.image-lightbox').dataset.firstOpened = '';
    });
    const shown = () =>
      browser.execute(() => {
        const dialog = document.querySelector('.image-lightbox[open]');
        return [
          dialog?.getAttribute('aria-label'),
          dialog?.querySelector('.lightbox-steps output')?.textContent,
        ];
      });
    const expectShown = (expected) =>
      browser.waitUntil(async () => JSON.stringify(await shown()) === JSON.stringify(expected), {
        timeoutMsg: `the lightbox never showed ${expected.join(', ')}`,
      });
    await expectShown(['Chart', '1 of 7']);
    for (const expected of [
      ['Wide sheet', '2 of 7'],
      ['Status strip of the nightly build', '3 of 7'],
      ['Wide sheet again', '4 of 7'],
      ['Status strip of the nightly build again', '5 of 7'],
      ['Second PNG', '6 of 7'],
      ['Second JPEG', '7 of 7'],
    ]) {
      await browser.keys('ArrowRight');
      await expectShown(expected);
      await decoded('.image-lightbox img');
    }
    await screenshot('test-results/images-stepped.png');
    await browser.keys('ArrowRight');
    await expectShown(['Second JPEG', '7 of 7']);
    await browser.keys('ArrowLeft');
    await expectShown(['Second PNG', '6 of 7']);
    assert.equal(await $('.image-lightbox[data-first-opened]').isExisting(), true);
    await browser.keys('Escape');
    await $('.image-lightbox').waitForExist({ reverse: true });
    assert.equal(await opener.isFocused(), true);

    // A plan in the workspace pane is a series of its own, in the order its
    // images appear. The transcript's images are not among them, nor are
    // those of the image tabs that stay open, hidden, beside it.
    const plan = await invoke('workflow', {
      threadId,
      operation: 'create_plan',
      input: {
        name: 'Plan with images',
        overview: 'Step through the images of a plan.',
        plan: '# Plan\n\n![Plan PNG](screenshots/preview.png)\n\n![Plan missing](screenshots/missing.png)\n\n![Plan chart](screenshots/chart.svg)',
        todos: [],
      },
    });
    await invoke('workflow', {
      threadId,
      operation: 'ui',
      input: { action: 'open_document', document: `artifact:${plan.id}` },
    });
    const planPanel = `[role="tabpanel"][aria-labelledby="tab-plan:${plan.id}"]`;
    await $(planPanel).waitForDisplayed();
    await decoded(`${planPanel} .image-thumbnail img[alt="Plan PNG"]`);
    await decoded(`${planPanel} .image-thumbnail img[alt="Plan chart"]`);
    await $(`${planPanel} .image-thumbnail img[alt="Plan PNG"]`).click();
    await $('.image-lightbox[open]').waitForDisplayed();
    await expectShown(['Plan PNG', '1 of 2']);
    await browser.keys('ArrowRight');
    await expectShown(['Plan chart', '2 of 2']);
    await decoded('.image-lightbox img');
    await browser.keys('ArrowRight');
    await expectShown(['Plan chart', '2 of 2']);
    await browser.keys('ArrowLeft');
    await expectShown(['Plan PNG', '1 of 2']);
    await browser.keys('Escape');
    await $('.image-lightbox').waitForExist({ reverse: true });
  });
});
