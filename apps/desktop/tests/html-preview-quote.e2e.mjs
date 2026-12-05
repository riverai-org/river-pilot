import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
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

const page = `<!doctype html>
<html>
  <head><style>body { font: 16px sans-serif; } p { margin: 0 0 1em; }</style></head>
  <body>
    <h1>Release <em>notes</em></h1>
    <p id="first">Ship the <b>fix</b> <a href="https://example.com/fix">today</a>.</p>
    <ul>
      <li>Retry in the loop</li>
      <li id="last">Drop the <code>cache</code></li>
    </ul>
    <p id="other">Untouched paragraph</p>
    <script>
      const findText = (phrase) => {
        const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
        let node = walker.nextNode();
        while (node && !node.data.includes(phrase)) node = walker.nextNode();
        return node;
      };
      const glyphPoint = (phrase, edge) => {
        const node = findText(phrase);
        const start = node.data.indexOf(phrase) + (edge === 'start' ? 0 : phrase.length - 1);
        const range = document.createRange();
        range.setStart(node, start);
        range.setEnd(node, start + 1);
        const rect = range.getBoundingClientRect();
        return { x: rect.left + (edge === 'start' ? 1 : rect.width - 1), y: rect.top + rect.height / 2 };
      };
      const report = (kind) => parent.postMessage({
        __quoteProbe: kind,
        selected: window.getSelection().toString(),
        points: {
          shipStart: glyphPoint('Ship the', 'start'),
          dropEnd: glyphPoint('Drop the', 'end'),
          untouchedStart: glyphPoint('Untouched', 'start'),
          paragraphEnd: glyphPoint('paragraph', 'end'),
        },
      }, '*');
      requestAnimationFrame(() => report('ready'));
      document.addEventListener('selectionchange', () => report('selection'));
      window.addEventListener('message', (event) => {
        if (event.data && event.data.__selectRange) {
          const [from, to] = event.data.__selectRange;
          const startNode = findText(from);
          const endNode = findText(to);
          const range = document.createRange();
          range.setStart(startNode, startNode.data.indexOf(from));
          range.setEnd(endNode, endNode.data.indexOf(to) + to.length);
          window.focus();
          const sel = window.getSelection();
          sel.removeAllRanges();
          sel.addRange(range);
          report('selected');
        }
      });
    </script>
  </body>
</html>
`;

async function listenProbes() {
  await browser.execute(() => {
    window.__quoteProbes = [];
    window.__previewSelection = '';
    if (window.__quoteListening) return;
    window.__quoteListening = true;
    window.addEventListener('message', (event) => {
      if (event.data && typeof event.data === 'object' && event.data.__quoteProbe) {
        window.__quoteProbes.push(event.data);
      }
    });
    void window.__TAURI__.event.listen('river-pilot-page-preview', ({ payload }) => {
      if (payload.kind === 'selection') window.__previewSelection = payload.text;
    });
  });
}

function point(name) {
  return browser.execute(
    (selector, name) => {
      const box = document.querySelector(selector).getBoundingClientRect();
      const latest = window.__quoteProbes[window.__quoteProbes.length - 1];
      const pt = latest.points[name];
      return { x: box.left + pt.x, y: box.top + pt.y, width: window.innerWidth };
    },
    FRAME,
    name,
  );
}

const send = (input) => invoke('test_gdk_input', { input });

async function recordKeys() {
  await browser.execute(() => {
    window.__windowKeys = [];
    window.__frameKeys = 0;
    if (window.__recordingKeys) return;
    window.__recordingKeys = true;
    window.addEventListener('keydown', (event) => window.__windowKeys.push(event.key), true);
    void window.__TAURI__.event.listen('river-pilot-frame-key', () => {
      window.__frameKeys += 1;
    });
  });
}

async function pressQuoteHeard() {
  const heard = await browser.execute(() => window.__frameKeys);
  await send({ kind: 'key', key: 'e', ctrl: true, shift: false });
  await browser.waitUntil(async () => (await browser.execute(() => window.__frameKeys)) > heard, {
    timeoutMsg: 'the host never told the window of the key',
  });
}

async function threadShowing(title, file, contents) {
  await $('.sidebar').waitForExist();
  const id = randomUUID();
  await invoke('workflow', {
    threadId: id,
    operation: 'create',
    input: { title, cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
  });
  await $(`[data-thread="${id}"] .thread-select`).click();
  const composer = $('[aria-label="Message"]');
  await composer.waitForDisplayed();
  const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, file);
  await writeFile(path, contents);
  await invoke('workflow', {
    threadId: id,
    operation: 'ui',
    input: { action: 'open_document', document: path },
  });
  return composer;
}

async function frameShown() {
  await $(FRAME).waitForDisplayed();
  await browser.waitUntil(
    () => browser.execute(() => window.__quoteProbes.length > 0),
    { timeoutMsg: 'the preview page never loaded' },
  );
  assert.equal(
    await browser.execute((selector) => document.querySelector(selector).getAttribute('sandbox'), FRAME),
    'allow-scripts',
  );
}

function frameState() {
  return browser.execute((selector) => {
    const frame = document.querySelector(selector);
    const latest = window.__quoteProbes[window.__quoteProbes.length - 1];
    return {
      selected: latest?.selected ?? '',
      bridgedSelection: window.__previewSelection,
      focused: document.activeElement === frame,
    };
  }, FRAME);
}

const QUOTED = '> Ship the fix today.\n>\n> Retry in the loop\n> Drop the\n\n';

describe('Quote selection in an HTML preview', () => {
  it('quotes the page selection for the shortcut the host hears with the keyboard in the frame', async () => {
    await listenProbes();
    const composer = await threadShowing('HTML quote, any platform', 'quote-host.html', page);
    await frameShown();

    await browser.execute((selector) => {
      const frame = document.querySelector(selector);
      frame.focus();
      frame.contentWindow.postMessage({ __selectRange: ['Ship the', 'Drop the'] }, '*');
    }, FRAME);
    await browser.waitUntil(
      async () => (await frameState()).bridgedSelection.includes('Drop the'),
      { timeoutMsg: 'isolated world never reported the selection to the host' },
    );
    assert.equal((await frameState()).focused, true, 'the keyboard is in the frame');

    const mac = process.platform === 'darwin';
    await browser.execute(
      (mac) =>
        window.__TAURI__.event.emit('river-pilot-frame-key', {
          key: 'e',
          code: 'KeyE',
          metaKey: mac,
          ctrlKey: !mac,
          shiftKey: false,
          altKey: false,
          repeat: false,
        }),
      mac,
    );
    await browser
      .waitUntil(async () => (await composer.getValue()) === QUOTED, {
        timeoutMsg: 'the selection never reached the composer as a quote',
      })
      .catch(async (error) => {
        throw new Error(`The composer holds ${JSON.stringify(await composer.getValue())}`, {
          cause: error,
        });
      });
    await browser.waitUntil(async () => (await frameState()).selected === '', {
      timeoutMsg: 'the quote did not clear the frame selection',
    });
  });

  it('quotes text dragged over in the sandboxed page with the shortcut, pressed as a keyboard does', async function () {
    if (process.platform !== 'linux') this.skip();
    await listenProbes();
    const composer = await threadShowing('HTML quote fixture', 'quote-report.html', page);
    await frameShown();
    await recordKeys();
    const pressQuote = pressQuoteHeard;

    const from = await point('shipStart');
    const to = await point('dropEnd');
    await send({ kind: 'drag', x: from.x, y: from.y, toX: to.x, toY: to.y, width: from.width });
    await browser.waitUntil(async () => (await frameState()).bridgedSelection.includes('Drop the'), {
      timeoutMsg: 'the drag never selected the page text',
    });
    assert.equal((await frameState()).focused, true, 'the keyboard is in the frame');

    await pressQuote();
    await browser
      .waitUntil(async () => (await composer.getValue()) === QUOTED, {
        timeoutMsg: 'the selection never reached the composer as a quote',
      })
      .catch(async (error) => {
        throw new Error(`The composer holds ${JSON.stringify(await composer.getValue())}`, {
          cause: error,
        });
      });
    assert.deepEqual(
      await browser.execute(() => window.__windowKeys),
      [],
      "the window's listeners never heard the key pressed in the frame",
    );
    await browser.waitUntil(async () => (await frameState()).selected === '', {
      timeoutMsg: 'the quote did not clear the selection',
    });
    await browser.waitUntil(
      () => browser.execute(() => document.activeElement?.getAttribute('aria-label') === 'Message'),
      { timeoutMsg: 'the composer never took focus after the quote' },
    );

    // A click in the page selects nothing: the shortcut quotes nothing.
    const other = await point('untouchedStart');
    await send({
      kind: 'drag',
      x: other.x,
      y: other.y,
      toX: other.x,
      toY: other.y,
      width: other.width,
    });
    await browser.waitUntil(async () => (await frameState()).focused, {
      timeoutMsg: 'the click never put the keyboard in the frame',
    });
    assert.equal((await frameState()).selected, '');
    await pressQuote();
    assert.equal(await composer.getValue(), QUOTED, 'nothing selected, nothing quoted');

    // A selection within one block quotes on its own line after the first quote.
    const start = await point('untouchedStart');
    const end = await point('paragraphEnd');
    await send({
      kind: 'drag',
      x: start.x,
      y: start.y,
      toX: end.x,
      toY: end.y,
      width: start.width,
    });
    await browser.waitUntil(
      async () => (await frameState()).bridgedSelection === 'Untouched paragraph',
      { timeoutMsg: 'the second drag never selected the paragraph' },
    );
    await pressQuote();
    await browser.waitUntil(
      async () => (await composer.getValue()) === `${QUOTED}> Untouched paragraph\n\n`,
      { timeoutMsg: 'the second selection never reached the composer' },
    );
    assert.deepEqual(await browser.execute(() => window.__windowKeys), []);
  });

  it('leaves the shortcut elsewhere as it was, pressed as a keyboard does', async function () {
    if (process.platform !== 'linux') this.skip();
    const composer = await threadShowing(
      'Markdown quote fixture',
      'quote-notes.md',
      '# Notes\n\nShip the fix today.\n',
    );
    const markdown = '.workspace-panel:not([hidden]) .file-preview .markdown';
    await browser.waitUntil(
      async () => (await $(markdown).getText()).includes('Ship the fix today'),
      { timeoutMsg: 'the Markdown file preview never showed' },
    );
    await recordKeys();
    const box = await browser.execute((selector) => {
      const body = document.querySelector(selector);
      const walker = document.createTreeWalker(body, window.NodeFilter.SHOW_TEXT);
      let node = walker.nextNode();
      while (node && !node.data.includes('fix today')) node = walker.nextNode();
      const glyph = (offset) => {
        const range = document.createRange();
        range.setStart(node, offset);
        range.setEnd(node, offset + 1);
        return range.getBoundingClientRect();
      };
      const start = glyph(node.data.indexOf('fix today'));
      const end = glyph(node.data.indexOf('fix today') + 'fix today'.length - 1);
      return {
        x: start.left + 1,
        y: start.top + start.height / 2,
        toX: end.right - 1,
        toY: end.top + end.height / 2,
        width: window.innerWidth,
      };
    }, markdown);
    await send({ kind: 'drag', ...box });
    await browser.waitUntil(
      async () => (await browser.execute(() => window.getSelection().toString())) === 'fix today',
      { timeoutMsg: 'the drag never selected the Markdown text' },
    );
    await send({ kind: 'key', key: 'e', ctrl: true, shift: false });
    await browser.waitUntil(async () => (await composer.getValue()) === '> fix today\n\n', {
      timeoutMsg: 'the shortcut never quoted the Markdown selection',
    });
    assert.deepEqual(await browser.execute(() => window.__windowKeys), ['e']);
    await browser.waitUntil(
      () => browser.execute(() => document.activeElement?.getAttribute('aria-label') === 'Message'),
      { timeoutMsg: 'the composer never took focus after the quote' },
    );
    await pressQuoteHeard();
    assert.equal(await composer.getValue(), '> fix today\n\n');
    assert.deepEqual(await browser.execute(() => window.__windowKeys), ['e', 'e']);
  });

  it('survives DOM-clobbered document members and clears cached text on oversized selections', async () => {
    await listenProbes();
    const clobberedPage = `<!doctype html><html><body>
      <form name="addEventListener"></form>
      <form name="getElementById"></form>
      <form name="getElementsByName"></form>
      <p id="short">Select this preview text.</p>
      <p id="huge"></p>
      <script>
        Document.prototype.getElementById.call(document, 'huge').textContent = 'a'.repeat(300000);
        const selectId = (id) => {
          const el = Document.prototype.getElementById.call(document, id);
          const range = document.createRange();
          range.selectNodeContents(el);
          window.focus();
          const sel = window.getSelection();
          sel.removeAllRanges();
          sel.addRange(range);
        };
        parent.postMessage({ __quoteProbe: 'clobbered-ready', selected: '' }, '*');
        window.addEventListener('message', (event) => {
          if (event.data && event.data.__selectId) selectId(event.data.__selectId);
        });
      </script>
    </body></html>`;
    const composer = await threadShowing(
      'HTML quote clobber & overflow',
      'quote-clobber.html',
      clobberedPage,
    );
    await frameShown();

    await browser.execute((selector) => {
      const frame = document.querySelector(selector);
      frame.focus();
      frame.contentWindow.postMessage({ __selectId: 'short' }, '*');
    }, FRAME);
    await browser.waitUntil(
      async () => (await frameState()).bridgedSelection === 'Select this preview text.',
      { timeoutMsg: 'DOM-clobbered page did not report its selection' },
    );

    // Selecting > 256 KiB must clear the cached selection rather than leaving the
    // earlier short selection quotable.
    await browser.execute((selector) => {
      const frame = document.querySelector(selector);
      frame.focus();
      frame.contentWindow.postMessage({ __selectId: 'huge' }, '*');
    }, FRAME);
    await browser.waitUntil(
      async () => (await frameState()).bridgedSelection === '',
      { timeoutMsg: 'oversized selection did not clear the cached selection' },
    );

    await recordKeys();
    const heard = await browser.execute(() => window.__frameKeys);
    const mac = process.platform === 'darwin';
    await browser.execute(
      (mac) =>
        window.__TAURI__.event.emit('river-pilot-frame-key', {
          key: 'e',
          code: 'KeyE',
          metaKey: mac,
          ctrlKey: !mac,
          shiftKey: false,
          altKey: false,
          repeat: false,
        }),
      mac,
    );
    await browser.waitUntil(async () => (await browser.execute(() => window.__frameKeys)) > heard, {
      timeoutMsg: 'quote key event was not observed by the window',
    });
    assert.equal(
      await composer.getValue(),
      '',
      'stale short text must not be quoted after oversized selection',
    );
  });
});
