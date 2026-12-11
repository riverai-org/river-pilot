import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { browser, $, $$ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { readTranscript } from './transcript.mjs';

async function invoke(command, args = {}) {
  const result = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (result.error) throw new Error(result.error);
  return result.value;
}

const png =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6WmcAAAAASUVORK5CYII=';

/**
 * Dispatches file drag events on the first element matching `selector`,
 * reusing one DataTransfer per drag, and reports which were handled.
 */
async function drag(selector, steps) {
  return browser.execute(
    (selector, steps, png) => {
      if (!window.__riverPilotDrag) {
        window.__riverPilotDrag = new DataTransfer();
        window.__riverPilotDrag.items.add(
          new window.File(
            [Uint8Array.from(window.atob(png), (char) => char.charCodeAt(0))],
            'dropped.png',
            { type: 'image/png' },
          ),
        );
      }
      const transfer = window.__riverPilotDrag;
      const handled = steps.map((type) => {
        const event = new DragEvent(type, {
          bubbles: true,
          cancelable: true,
          dataTransfer: transfer,
        });
        document.querySelector(selector).dispatchEvent(event);
        return event.defaultPrevented;
      });
      if (steps.includes('drop')) delete window.__riverPilotDrag;
      return handled;
    },
    selector,
    steps,
    png,
  );
}

const ready = () => $('.composer.drop-ready');

describe('Dropping files into a thread', () => {
  it('attaches a file dropped on the transcript and sends it with the message', async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Dropped file', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-select*=Dropped file`).click();
    await $('.transcript-scroll').waitForDisplayed();

    assert.deepEqual(await drag('.transcript-scroll', ['dragenter']), [false]);
    await ready().waitForExist();
    assert.deepEqual(await drag('.transcript-scroll', ['dragover', 'drop']), [true, true]);
    await ready().waitForExist({ reverse: true });
    await $('button[aria-label="Remove attachment Image 1"]').waitForDisplayed();
    // The thumbnail shows the dropped file itself, read in the window, not back from the host.
    await browser.waitUntil(
      () =>
        browser.execute(() => {
          const image = document.querySelector('.composer .tray img[alt="Image 1"]');
          return !!image?.complete && image.naturalWidth > 0 && image.src.startsWith('data:');
        }),
      { timeoutMsg: 'the dropped picture never showed in the composer' },
    );

    // A picture writes nothing into the text: it waits in the tray as Image 1.
    const message = $('[aria-label="Message"]');
    assert.equal(await message.getValue(), '');
    assert.equal(await $('.composer .attachment-label').getText(), 'Image 1');
    await message.addValue('needs a caption');
    await $('button[aria-label="Send"]').click();
    let sent;
    await browser.waitUntil(async () => {
      sent = (await readTranscript(invoke, id)).find(
        (item) => item.kind === 'user' && item.attachments?.length,
      );
      return !!sent;
    });
    assert.equal(sent.attachments[0].name, 'Image 1');
    assert.equal(sent.attachments[0].mediaType, 'image/png');
    assert.deepEqual(await readFile(sent.attachments[0].path), Buffer.from(png, 'base64'));
    const linkTarget = /^[a-zA-Z]:[\\/]/.test(sent.attachments[0].path)
      ? sent.attachments[0].path.replace(/\\/g, '/')
      : sent.attachments[0].path;
    // Sent, the message links the picture by its name, so any daemon reads which file it is.
    assert.equal(sent.text, `needs a caption\n\n[Image 1](<${linkTarget}>)`);
    assert.ok(
      !sent.text.includes('\u202f') && !sent.text.includes('\u2007'),
      `sent picture message must not contain chip padding: ${JSON.stringify(sent.text)}`,
    );
    // The sent message shows the link as a file chip.
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          [...document.querySelectorAll('.message.user a.file-reference')].some(
            (chip) => chip.textContent.trim() === 'Image 1',
          ),
        ),
      { timeoutMsg: 'the sent message did not show the link as a file chip' },
    );
  });

  it('links pasted files where the caret is, numbering a name another file has', async () => {
    const message = $('[aria-label="Message"]');
    await message.setValue('Compare with');
    /** Pastes a file named image.pdf with `bytes` at `caret`, or at the end. */
    const paste = (bytes, caret) =>
      browser.execute(
        (bytes, caret) => {
          const input = document.querySelector('[aria-label="Message"]');
          input.focus();
          const at = caret ?? input.value.length;
          input.setSelectionRange(at, at);
          const files = new DataTransfer();
          files.items.add(
            new window.File([new Uint8Array(bytes)], 'image.pdf', { type: 'application/pdf' }),
          );
          const event = new window.ClipboardEvent('paste', {
            bubbles: true,
            cancelable: true,
            clipboardData: files,
          });
          input.dispatchEvent(event);
          return event.defaultPrevented;
        },
        bytes,
        caret,
      );
    /** An attachment chip as the composer textarea shows it (`chipText(label, false)`). */
    const chip = (label) => `\u202f${label}\u202f`;
    const shows = (value) =>
      browser.waitUntil(async () => (await message.getValue()) === value, {
        timeoutMsg: `the message box never read ${JSON.stringify(value)}`,
      });
    assert.equal(await paste([...Buffer.from(png, 'base64')], 'Compare'.length), true);
    await shows(`Compare ${chip('image.pdf')} with`);
    assert.equal(await paste([1, 2, 3]), true);
    await shows(`Compare ${chip('image.pdf')} with ${chip('image 2.pdf')} `);
    // The first file again is the same file, so the same link once it lands.
    assert.equal(await paste([...Buffer.from(png, 'base64')]), true);
    await shows(`Compare ${chip('image.pdf')} with ${chip('image 2.pdf')} ${chip('image.pdf')} `);
    // Both land, with their chips in place.
    await browser.waitUntil(
      async () => (await $$('.composer .tray > li:not([aria-busy])')).length === 2,
    );
    await browser.saveScreenshot('test-results/composer-pasted-links.png');
    const draft = await browser.execute(() =>
      [...document.querySelectorAll('.composer .composer-attachment')].map((el) => el.textContent),
    );
    assert.deepEqual(draft, [chip('image.pdf'), chip('image 2.pdf'), chip('image.pdf')]);
    // Deleting a chip keeps a file another chip still links, and takes out
    // the file it was the last link to; undo brings both back.
    const tiles = async () => (await $$('.composer .tray > li')).length;
    await browser.execute(() => {
      const input = document.querySelector('[aria-label="Message"]');
      input.focus();
      input.setSelectionRange(input.value.length, input.value.length);
    });
    await browser.keys(['Backspace', 'Backspace']);
    await shows(`Compare ${chip('image.pdf')} with ${chip('image 2.pdf')} `);
    assert.equal(await tiles(), 2);
    await browser.keys(['Backspace', 'Backspace']);
    await shows(`Compare ${chip('image.pdf')} with `);
    await browser.waitUntil(async () => (await tiles()) === 1, {
      timeoutMsg: 'the file whose last chip was deleted stayed in the tray',
    });
    await browser.keys(['Control', 'z', 'Control']);
    await shows(`Compare ${chip('image.pdf')} with ${chip('image 2.pdf')} ${chip('image.pdf')} `);
    await browser.waitUntil(async () => (await tiles()) === 2, {
      timeoutMsg: 'undo did not bring the file back',
    });
    await $('[aria-label="Remove attachment image.pdf"]').click();
    await shows(`Compare with ${chip('image 2.pdf')} `);
    await $('[aria-label="Remove attachment image.pdf"]').click();
    await shows('Compare with ');
    await message.setValue('');
  });

  it('brings a cut message’s files where it is pasted, in its own thread or another', async () => {
    const gif = 'R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';
    const message = $('[aria-label="Message"]');
    const tiles = () =>
      browser.execute(
        () => document.querySelectorAll('.composer .tray > li:not([aria-busy])').length,
      );
    // Two files, each pasted, with a link to each in the text. (A picture writes no link:
    // it waits as Image N and is linked as the message is sent.)
    for (const [bytes, name, type] of [
      [png, 'image.pdf', 'application/pdf'],
      [gif, 'dot.txt', 'text/plain'],
    ])
      await browser.execute(
        (bytes, name, type) => {
          const input = document.querySelector('[aria-label="Message"]');
          input.focus();
          const files = new DataTransfer();
          files.items.add(
            new window.File(
              [Uint8Array.from(window.atob(bytes), (char) => char.charCodeAt(0))],
              name,
              {
                type,
              },
            ),
          );
          input.dispatchEvent(
            new window.ClipboardEvent('paste', {
              bubbles: true,
              cancelable: true,
              clipboardData: files,
            }),
          );
        },
        bytes,
        name,
        type,
      );
    await message.addValue('look alike');
    await browser.waitUntil(async () => (await tiles()) === 2, {
      timeoutMsg: 'the pasted files never landed',
    });
    /** Cuts the whole message the way the browser does, and returns what went on the clipboard. */
    const cut = () =>
      browser.execute(() => {
        let text = '';
        const take = (event) => (text = event.clipboardData.getData('text/plain'));
        window.addEventListener('cut', take);
        const input = document.querySelector('[aria-label="Message"]');
        input.focus();
        input.select();
        document.execCommand('cut');
        window.removeEventListener('cut', take);
        return text;
      });
    /** Pastes `text` the way the browser does: a paste event, then the text where it was not taken. */
    const pasteText = (text) =>
      browser.execute((text) => {
        const input = document.querySelector('[aria-label="Message"]');
        input.focus();
        const data = new DataTransfer();
        data.setData('text/plain', text);
        const event = new window.ClipboardEvent('paste', {
          bubbles: true,
          cancelable: true,
          clipboardData: data,
        });
        input.dispatchEvent(event);
        if (!event.defaultPrevented) document.execCommand('insertText', false, text);
      }, text);
    const text = await cut();
    const paths = [...text.matchAll(/\(<([^<>]+\/attachments\/[0-9a-f]{64}\.\w+)>\)/g)].map(
      (match) => match[1],
    );
    assert.equal(paths.length, 2, text);
    assert.ok(
      !text.includes('\u202f') && !text.includes('\u2007'),
      `cut message must not contain chip padding: ${JSON.stringify(text)}`,
    );
    assert.equal(await message.getValue(), '');
    await browser.waitUntil(async () => (await tiles()) === 0, {
      timeoutMsg: 'the cut message left its files in the tray',
    });
    // Pasted back, the message has its files again.
    await pasteText(text);
    await browser.waitUntil(async () => (await tiles()) === 2, {
      timeoutMsg: 'the message pasted back did not bring its files',
    });
    assert.equal(await cut(), text);

    // Pasted into another thread, it brings them there too.
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Pasted message', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`.thread-select*=Pasted message`).click();
    await browser.waitUntil(async () => (await message.getValue()) === '');
    await pasteText(text);
    await browser.waitUntil(async () => (await tiles()) === 2, {
      timeoutMsg: 'the message pasted into another thread did not bring its files',
    });
    await $('button[aria-label="Send"]').click();
    let sent;
    await browser.waitUntil(async () => {
      sent = (await readTranscript(invoke, id)).find(
        (item) => item.kind === 'user' && item.attachments?.length,
      );
      return !!sent;
    });
    const normalize = (value) =>
      /^[a-zA-Z]:[\\/]/.test(value) ? value.replace(/\\/g, '/') : value;
    assert.equal(sent.text, text);
    assert.ok(
      !sent.text.includes('\u202f') && !sent.text.includes('\u2007'),
      `sent message must not contain chip padding: ${JSON.stringify(sent.text)}`,
    );
    assert.deepEqual(
      sent.attachments.map((file) => [normalize(file.path), file.name, file.mediaType]),
      [
        [paths[0], 'image.pdf', 'application/pdf'],
        [paths[1], 'dot.txt', 'text/plain'],
      ],
    );
    assert.deepEqual(await readFile(paths[1]), Buffer.from(gif, 'base64'));
  });

  it('keeps a large picture to its tile while it uploads and after it lands', async () => {
    // Uploads are held where the window hands them to the app, until released.
    await browser.execute(() => {
      const original = window.fetch;
      const url = window.__TAURI_INTERNALS__.convertFileSrc('save_attachment', 'ipc');
      window.__riverPilotHeldUploads = [];
      window.__riverPilotReleaseUploads = () => {
        window.fetch = original;
        for (const release of window.__riverPilotHeldUploads) release();
      };
      window.fetch = (input, options) =>
        input === url
          ? new Promise((resolve) =>
              window.__riverPilotHeldUploads.push(() => resolve(original(input, options))),
            )
          : original(input, options);
    });
    await browser.execute(async () => {
      const canvas = document.createElement('canvas');
      canvas.width = 1000;
      canvas.height = 600;
      const context = canvas.getContext('2d');
      context.fillStyle = '#2563eb';
      context.fillRect(0, 0, 1000, 600);
      const wide = await new Promise((resolve) => canvas.toBlob(resolve, 'image/png'));
      const files = new DataTransfer();
      files.items.add(new window.File([wide], 'wide.png', { type: 'image/png' }));
      const input = document.querySelector('.composer input[type="file"]');
      input.files = files.files;
      input.dispatchEvent(new Event('change', { bubbles: true }));
    });
    const tile = (busy) =>
      browser.execute((busy) => {
        const item = document.querySelector(
          `.composer .tray > li${busy ? '[aria-busy="true"]' : ':not([aria-busy])'}`,
        );
        // Named Image 1 once it lands; while it uploads it has no name of its own to show.
        const image = item?.querySelector('img');
        if (!image?.complete || image.naturalWidth !== 1000) return null;
        const box = item.getBoundingClientRect();
        return { width: Math.round(box.width), height: Math.round(box.height) };
      }, busy);
    let uploading;
    await browser.waitUntil(async () => !!(uploading = await tile(true)), {
      timeoutMsg: 'the uploading picture never showed',
    });
    assert.deepEqual(uploading, { width: 56, height: 56 });
    await browser.saveScreenshot('test-results/composer-uploading.png');
    assert.ok(await browser.execute(() => window.__riverPilotHeldUploads.length === 1));
    await browser.execute(() => window.__riverPilotReleaseUploads());
    let landed;
    await browser.waitUntil(async () => !!(landed = await tile(false)), {
      timeoutMsg: 'the picture never landed',
    });
    assert.deepEqual(landed, { width: 56, height: 56 });
    await $('[aria-label="Remove attachment Image 1"]').click();
    await $('.composer .tray').waitForExist({ reverse: true });
  });

  it('refuses files dropped outside the thread without navigating away', async () => {
    const before = await browser.execute(() => window.location.href);
    assert.deepEqual(await drag('.sidebar', ['dragover', 'drop']), [true, true]);
    assert.equal(await browser.execute(() => window.location.href), before);
    assert.equal(await $('.sidebar').isExisting(), true);
  });
});
