import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';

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

const document = [
  'Inline $\\frac{a}{b}$ and $x^2$, but $5 and $10 stay prices.',
  '$$\n\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}\n$$',
  '```math\n\\sqrt{2}\n```',
  String.raw`TeX inline \(\frac{c}{d}\) and display \[\sqrt{3}\].`,
  '$$x^2 + y^2 = z^2$$',
  '\\[\n- x + y\n\\]',
  '\\[\n> x + y\n\\]',
  '\\[\n# x + y\n\\]',
  '\\[\n- z + w',
].join('\n\n');

describe('LaTeX Markdown rendering', () => {
  before(async () => {
    await $('.sidebar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Math fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'math.md');
    await writeFile(path, document);
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await browser.waitUntil(
      async () =>
        browser.execute(() => document.querySelectorAll('.file-preview math').length === 10),
      { timeoutMsg: 'The preview never rendered ten MathML expressions' },
    );
  });

  it('lays out MathML natively in the packaged WebView', async () => {
    const layout = await browser.execute(() => {
      const preview = document.querySelector('.file-preview');
      const box = (element) => element.getBoundingClientRect();
      const fraction = preview.querySelector('p math mfrac');
      const [numerator, denominator] = fraction.children;
      return {
        displays: [...preview.querySelectorAll('math')].map((math) => math.getAttribute('display')),
        sizes: [...preview.querySelectorAll('math')].map((math) => box(math).height),
        stacked: box(numerator).bottom <= box(denominator).top + 1,
        source: preview.querySelectorAll('code.language-math').length,
        text: preview.querySelector('p').textContent,
        markdownBlocks: preview.querySelectorAll('ul, blockquote, h1').length,
        invalidTex: preview.querySelector('.katex-error')?.textContent,
        annotations: [...preview.querySelectorAll('math annotation')]
          .slice(-3)
          .map((node) => node.textContent),
      };
    });
    assert.deepEqual(layout.displays, [
      null,
      null,
      'block',
      'block',
      null,
      'block',
      'block',
      'block',
      'block',
      'block',
    ]);
    assert.equal(layout.markdownBlocks, 0);
    assert.equal(layout.invalidTex, '# x + y');
    assert.deepEqual(layout.annotations, ['- x + y', '> x + y', '- z + w']);
    assert.ok(
      layout.sizes.every((height) => height > 8),
      `math has no layout: ${layout.sizes}`,
    );
    assert.ok(layout.stacked, 'the fraction numerator is not above its denominator');
    assert.equal(layout.source, 0);
    assert.match(layout.text, /\$5 and \$10 stay prices/);
  });

  it('copies the TeX source of a display block', async () => {
    await $('.file-preview .markdown-code-block .copy-code').click();
    assert.equal(
      await browser.execute(() => window.__riverPilotClipboard),
      '\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}',
    );
  });
});
