import { $, browser } from '@wdio/globals';

const appWidth = () => browser.execute(() => document.querySelector('.app').clientWidth);

/**
 * Resizes the window and waits until the page has laid out at the new width:
 * `setWindowSize` answers before WebKit relays the resize to the page, and
 * the window chrome differs by platform, so the app's width must change by as
 * much as the native window's did, and React's resize listener must commit the
 * matching `data-layout` threshold (`layoutMode.ts`).
 */
export async function resizeWindow(width, height) {
  const before = { native: (await browser.getWindowSize()).width, app: await appWidth() };
  await browser.setWindowSize(width, height);
  const native = (await browser.getWindowSize()).width;
  const expected = before.app + native - before.native;
  await browser.waitUntil(
    async () =>
      browser.execute((expected) => {
        const app = document.querySelector('.app');
        const expectedLayout =
          window.innerWidth < 720 ? 'narrow' : window.innerWidth < 1100 ? 'medium' : 'wide';
        return app.clientWidth === expected && app.dataset.layout === expectedLayout;
      }, expected),
    {
      timeoutMsg: `the page never laid out at the new window width: native ${before.native} → ${native}, app ${before.app} → ${await appWidth()}, expected ${expected}`,
    },
  );
}

/** Drags the document pane's splitter until the pane is `width` wide. */
export async function setPaneWidth(width) {
  await $('.document-pane[data-sliding]').waitForExist({
    reverse: true,
    timeoutMsg: 'the workspace pane never finished sliding into place',
  });
  return browser.execute((width) => {
    const handle = document.querySelector('[aria-label="Resize document pane"]');
    const pane = document.querySelector('.document-pane');
    const start = handle.getBoundingClientRect().left;
    const end = start + pane.getBoundingClientRect().width - width;
    // WebDriver emits MouseEvents; synthetic PointerEvents need a capture target.
    handle.setPointerCapture = () => {};
    handle.hasPointerCapture = () => false;
    handle.releasePointerCapture = () => {};
    const event = (type, clientX) =>
      new PointerEvent(type, { pointerId: 1, isPrimary: true, button: 0, clientX, bubbles: true });
    handle.dispatchEvent(event('pointerdown', start));
    window.dispatchEvent(event('pointermove', end));
    window.dispatchEvent(event('pointerup', end));
    return Math.round(pane.getBoundingClientRect().width);
  }, width);
}
