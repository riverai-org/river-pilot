import { browser } from '@wdio/globals';

export async function seedThreadOnReload(threadId) {
  await browser.execute((id) => {
    window.localStorage.setItem('river-pilot-selected', id);
    // Clear after the app's pagehide checkpoint, not before it.
    window.addEventListener(
      'pagehide',
      () => window.sessionStorage.removeItem('river-pilot-navigation'),
      { once: true },
    );
  }, threadId);
}
