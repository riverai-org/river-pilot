import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { before, describe, it } from 'mocha';
import { layoutDiagrams } from './mermaid-layout-fixtures.mjs';
import { setTheme } from './theme.mjs';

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

async function diagrams() {
  return browser.execute(() =>
    [...document.querySelectorAll('.mermaid-diagram img')].map((image) => {
      const svg = new window.DOMParser().parseFromString(
        decodeURIComponent(image.src.split(',')[1]),
        'image/svg+xml',
      );
      const host = document.createElement('div');
      host.style.cssText = 'position:absolute;width:0;height:0;overflow:hidden';
      host.append(document.importNode(svg.documentElement, true));
      document.body.append(host);
      const node = host.querySelector('.node rect, .node polygon, .actor, .classGroup rect');
      const fill = node ? window.getComputedStyle(node).fill : '';
      host.remove();
      const channels = fill
        .match(/\d+(\.\d+)?/g)
        ?.slice(0, 3)
        .map(Number);
      return {
        id: svg.documentElement.id,
        text: [...svg.querySelectorAll('text')].map((element) => element.textContent).join(' '),
        unsafe: svg.querySelectorAll('script, foreignObject, a, image, [onload], [onclick]').length,
        loaded: image.complete && image.naturalWidth > 0,
        fill,
        lightness:
          channels && (0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]) / 255,
        width: image.getBoundingClientRect().width,
        intrinsicWidth: svg.documentElement.viewBox.baseVal.width,
      };
    }),
  );
}

const fence = (source) => `\`\`\`mermaid\n${source}\n\`\`\``;
const sources = [
  'flowchart TD\n  A[Start] --> B[Finish]',
  'sequenceDiagram\n  Alice->>Bob: Hello\n  Bob-->>Alice: Welcome',
  'classDiagram\n  Animal <|-- Duck',
  'this is not a valid diagram',
  '---\nconfig:\n  securityLevel: loose\n  htmlLabels: true\n  themeCSS: ".mermaid-security-probe { display: none !important; }"\n---\nflowchart LR\n  A[Safe] --> B[Still safe]\n  click A "https://example.com"',
];

describe('Mermaid Markdown rendering', () => {
  const id = randomUUID();
  before(async () => {
    await $('.sidebar').waitForExist();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Mermaid fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    await $('[aria-label="Message"]').setValue('mermaid fixture');
    await $('[aria-label="Send"]').click();
    await $('.message.assistant .mermaid-diagram img').waitForExist();
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'diagrams.md');
    await writeFile(path, sources.map(fence).join('\n\n'));
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await browser.waitUntil(async () => {
      const images = await diagrams();
      return images.length === 5 && images.every((image) => image.loaded);
    });
  });

  it('renders several diagram types in chat and preview without leaving parser artifacts', async () => {
    const images = await diagrams();
    assert.match(images[0].text, /Start/);
    assert.match(images[1].text, /Finish/);
    assert.match(images[2].text, /Alice/);
    assert.match(images[3].text, /Animal/);
    assert.match(images[4].text, /Safe/);
    assert.ok(images.every((image) => image.unsafe === 0));
    assert.ok(images.every((image) => image.width <= image.intrinsicWidth + 1));
    assert.equal(images[0].id, images[1].id);
    assert.equal(new Set(images.slice(1).map((image) => image.id)).size, images.length - 1);
    assert.match(
      await $('.file-preview .mermaid-diagram [role="alert"]').getText(),
      /Could not render Mermaid diagram/,
    );
    const result = await browser.execute(() => ({
      invalidSource: document.querySelector('.file-preview .mermaid-diagram [role="alert"] + pre')
        ?.textContent,
      orphan: document.querySelectorAll('body > div[id^="dmermaid-"]').length,
    }));
    assert.equal(result.invalidSource, sources[3] + '\n');
    assert.equal(result.orphan, 0);
  });

  it('copies Mermaid source from a rendered diagram', async () => {
    await $('.file-preview .markdown-code-block .copy-code').click();
    assert.equal(await browser.execute(() => window.__riverPilotClipboard), sources[0] + '\n');
  });

  it("rerenders both surfaces' diagrams in the new theme's colours when switching themes", async () => {
    const theme = await $('html').getAttribute('data-theme');
    const next = theme === 'dark' ? 'light' : 'dark';
    const before = await diagrams();
    await setTheme(next);
    await browser.waitUntil(async () => {
      const after = await diagrams();
      return (
        after.length === before.length &&
        after.every((image, index) => image.loaded && image.id !== before[index].id)
      );
    });
    const after = await diagrams();
    const shown = (images) =>
      images.slice(0, 2).map(({ id, fill, lightness }) => ({ id, fill, lightness }));
    const surfaces = { before: shown(before), after: shown(after) };
    const dark = (image) => image.lightness < 0.5;
    assert.ok(
      [
        ...surfaces.before.map((image) => dark(image) === (theme === 'dark')),
        ...surfaces.after.map((image) => dark(image) === (next === 'dark')),
      ].every(Boolean),
      `each surface's flowchart node fill matches its theme: ${JSON.stringify({ theme, next, ...surfaces })}`,
    );
  });

  for (const theme of ['light', 'dark'])
    it(`fits long labels without clipping or overlap in ${theme} mode`, async () => {
      if ((await $('html').getAttribute('data-theme')) !== theme) await setTheme(theme);
      const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'diagram-layout.md');
      await writeFile(path, layoutDiagrams.map(fence).join('\n\n'));
      await invoke('workflow', {
        threadId: id,
        operation: 'ui',
        input: { action: 'open_document', document: path },
      });
      await browser.waitUntil(async () => (await diagrams()).length === layoutDiagrams.length + 5);
      const measurements = await browser.execute(() =>
        [...document.querySelectorAll('.file-preview .mermaid-diagram img')]
          .filter((image) => image.getClientRects().length > 0)
          .map((image) => {
            const parsed = new window.DOMParser().parseFromString(
              decodeURIComponent(image.src.split(',')[1]),
              'image/svg+xml',
            );
            const svg = document.importNode(parsed.documentElement, true);
            const viewBox = svg.viewBox.baseVal;
            svg.setAttribute('width', String(viewBox.width));
            svg.setAttribute('height', String(viewBox.height));
            svg.style.maxWidth = 'none';
            svg.querySelectorAll('style').forEach((style) => {
              style.nonce = document.querySelector('style[nonce]')?.nonce ?? '';
            });
            const host = document.createElement('div');
            host.style.cssText = 'position: absolute; left: 0; top: 0; visibility: hidden;';
            host.append(svg);
            document.body.append(host);
            const bounds = svg.getBoundingClientRect();
            const labels = [...svg.querySelectorAll('text')]
              .filter((text) => text.textContent.trim())
              .map((text) => ({
                text: text.textContent,
                bounds: text.getBoundingClientRect().toJSON(),
              }));
            const clipped = labels
              .filter(
                ({ bounds: label }) =>
                  label.left < bounds.left - 1 ||
                  label.right > bounds.right + 1 ||
                  label.top < bounds.top - 1 ||
                  label.bottom > bounds.bottom + 1,
              )
              .map((label) => label.text);
            const overlaps = labels.flatMap((a, i) =>
              labels
                .slice(i + 1)
                .filter(
                  (b) =>
                    Math.min(a.bounds.right, b.bounds.right) -
                      Math.max(a.bounds.left, b.bounds.left) >
                      1 &&
                    Math.min(a.bounds.bottom, b.bounds.bottom) -
                      Math.max(a.bounds.top, b.bounds.top) >
                      1,
                )
                .map((b) => [a.text, b.text]),
            );
            const decorated = [
              ...svg.querySelectorAll('rect, path, polygon, circle, ellipse'),
            ].filter((element) => {
              const style = window.getComputedStyle(element);
              return (
                style.filter !== 'none' ||
                style.stroke.includes('url(') ||
                style.fill.includes('url(')
              );
            }).length;
            const result = {
              clipped,
              overlaps,
              decorated,
              width: image.getBoundingClientRect().width,
              naturalWidth: viewBox.width,
            };
            host.remove();
            return result;
          }),
      );
      assert.equal(measurements.length, layoutDiagrams.length);
      for (const [index, result] of measurements.entries()) {
        assert.deepEqual(result.clipped, [], `Diagram ${index} clips labels`);
        assert.deepEqual(result.overlaps, [], `Diagram ${index} overlaps labels`);
        assert.equal(result.decorated, 0, `Diagram ${index} has gradients or shadows`);
        assert.ok(result.width <= result.naturalWidth + 1, `Diagram ${index} is enlarged`);
      }
    });

  it('expands a diagram over its own pane, then zooms and pans it', async () => {
    const wide =
      'flowchart LR\n  SDK["Python SDK"] --> NLB["AWS NLB"] --> Fleet["fleet scheduler"]' +
      ' --> Gateway["ZoomGateway"] --> Worker["sandbox worker"] --> Sandbox["gVisor sandbox"]';
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'diagram-zoom.md');
    await writeFile(path, fence(wide));
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    // Mermaid splits labels into one tspan per word, and other previews may stay mounted.
    await browser.waitUntil(() =>
      browser.execute(() => {
        const image = [...document.querySelectorAll('.file-preview .mermaid-diagram img')].find(
          (image) =>
            image.getClientRects().length > 0 &&
            decodeURIComponent(image.src).includes('ZoomGateway'),
        );
        if (!image?.complete || image.naturalWidth === 0) return false;
        image.closest('.markdown-code-block').dataset.zoomTarget = '';
        return true;
      }),
    );
    const inline = await browser.execute(
      () =>
        document.querySelector('[data-zoom-target] .mermaid-diagram img').getBoundingClientRect()
          .width,
    );
    await $('[data-zoom-target] .expand-diagram').click();
    await $('dialog.diagram-lightbox').waitForDisplayed();
    const measure = () =>
      browser.execute(() => {
        const dialog = document.querySelector('dialog.diagram-lightbox');
        const viewer = dialog.querySelector('.zoom-viewer');
        const image = viewer.querySelector('img');
        const pane = document.querySelector('.document-pane').getBoundingClientRect();
        const box = dialog.getBoundingClientRect();
        const shown = image.getBoundingClientRect();
        return {
          placed: image.hasAttribute('data-placed'),
          percent: dialog.querySelector('.zoom-percent').textContent,
          insidePane:
            box.width > 0 &&
            box.left >= pane.left &&
            box.right <= pane.right &&
            box.top >= pane.top &&
            box.bottom <= pane.bottom,
          viewer: viewer.getBoundingClientRect().toJSON(),
          image: shown.toJSON(),
          // WebKit reports an SVG image's laid-out size as natural; read the SVG's own.
          naturalWidth: new window.DOMParser().parseFromString(
            decodeURIComponent(image.src.split(',')[1]),
            'image/svg+xml',
          ).documentElement.viewBox.baseVal.width,
          scaledByTransform: /scale|matrix/.test(image.style.transform),
          gestures: typeof window.GestureEvent !== 'undefined',
        };
      });
    await browser.waitUntil(async () => (await measure()).placed);
    const fitted = await measure();
    assert.equal(fitted.insidePane, true, 'expanded diagram left its document pane');
    assert.ok(fitted.image.width > inline, 'the fitted diagram is not larger than the inline one');
    assert.ok(fitted.image.width <= fitted.viewer.width + 1);
    assert.equal(fitted.gestures, true, 'WKWebView has no WebKit pinch gesture events');

    await $('dialog.diagram-lightbox [aria-label="Zoom in"]').click();
    await $('dialog.diagram-lightbox [aria-label="Zoom in"]').click();
    // Two steps of 1.25×, and the image laid out at the scale the readout shows.
    const percent = (view) => Number.parseInt(view.percent, 10);
    const settled = (view) =>
      Math.abs((view.image.width / view.naturalWidth) * 100 - percent(view)) <= 1;
    await browser
      .waitUntil(async () => {
        const view = await measure();
        return percent(view) >= percent(fitted) * 1.5 && settled(view);
      })
      .catch(async () => {
        throw new Error(JSON.stringify({ fitted, now: await measure() }));
      });
    const zoomed = await measure();
    assert.equal(zoomed.scaledByTransform, false, 'zoom must resize the image, not scale a layer');

    // The WebKit driver has no pointer actions, so drag with synthetic events, as other specs do.
    await browser.execute(() => {
      const viewer = document.querySelector('dialog.diagram-lightbox .zoom-viewer');
      const box = viewer.getBoundingClientRect();
      const x = box.left + box.width / 2;
      const y = box.top + box.height / 2;
      const pointer = (type, clientX) =>
        viewer.dispatchEvent(
          new window.PointerEvent(type, {
            bubbles: true,
            button: 0,
            pointerId: 1,
            pointerType: 'mouse',
            isPrimary: true,
            clientX,
            clientY: y,
          }),
        );
      pointer('pointerdown', x);
      for (let step = 1; step <= 4; step++) pointer('pointermove', x - step * 20);
      pointer('pointerup', x - 80);
    });
    await browser.waitUntil(async () => (await measure()).image.left < zoomed.image.left - 40);

    const pinned = await browser.execute(() => {
      const viewer = document.querySelector('dialog.diagram-lightbox .zoom-viewer');
      const box = viewer.getBoundingClientRect();
      const at = { clientX: box.left + box.width / 3, clientY: box.top + box.height / 2 };
      const before = viewer.querySelector('img').getBoundingClientRect();
      viewer.dispatchEvent(
        new window.WheelEvent('wheel', {
          deltaY: -40,
          ctrlKey: true,
          bubbles: true,
          cancelable: true,
          ...at,
        }),
      );
      return { at, ratio: (at.clientX - before.left) / before.width };
    });
    await browser.waitUntil(async () => {
      const view = await measure();
      return percent(view) > percent(zoomed) && settled(view);
    });
    const after = await measure();
    assert.ok(
      Math.abs((pinned.at.clientX - after.image.left) / after.image.width - pinned.ratio) < 0.01,
      'Ctrl+wheel did not zoom around the pointer',
    );

    await browser.execute(() => {
      window.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    await $('dialog.diagram-lightbox').waitForExist({ reverse: true });
  });

  it('expands a chat diagram over the conversation', async () => {
    await $('.message.assistant .expand-diagram').click();
    await $('dialog.diagram-lightbox').waitForDisplayed();
    const inside = await browser.execute(() => {
      const box = document.querySelector('dialog.diagram-lightbox').getBoundingClientRect();
      const pane = document
        .querySelector('.message.assistant .mermaid-diagram')
        .closest('[data-lightbox-scope]')
        .getBoundingClientRect();
      return (
        box.width > 0 &&
        box.left >= pane.left &&
        box.right <= pane.right &&
        box.top >= pane.top &&
        box.bottom <= pane.bottom
      );
    });
    assert.equal(inside, true, 'expanded chat diagram left its pane');
    await $('dialog.diagram-lightbox [aria-label="Close diagram"]').click();
    await $('dialog.diagram-lightbox').waitForExist({ reverse: true });
  });
});
