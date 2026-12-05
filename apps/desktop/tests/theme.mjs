import { browser } from '@wdio/globals';

/** Waits until every finite animation in the window has finished, so a screenshot shows settled colors. */
export async function settleAnimations() {
  await browser.executeAsync((done) => {
    const settle = () => {
      const running = document.getAnimations().filter(
        (animation) =>
          animation.playState === 'running' &&
          animation.effect?.getComputedTiming().iterations !== Infinity &&
          // The setup wizard's carousel restarts its 7 s dot fill on animationend indefinitely.
          animation.animationName !== 'how-stay',
      );
      if (!running.length) return done();
      // WebKitGTK can advance an offscreen CSS transition to `playState === 'finished'` without
      // ever resolving its `.finished` promise, so poll on animation frames instead of blocking
      // solely on `.finished`.
      window.requestAnimationFrame(settle);
    };
    settle();
  });
}

/** Switches the window to `theme` and waits until its colors have finished changing. */
export async function setTheme(theme) {
  await browser.execute((theme) => {
    window.localStorage.setItem('river-pilot-theme', theme);
    window.dispatchEvent(new window.StorageEvent('storage', { key: 'river-pilot-theme' }));
  }, theme);
  await browser.waitUntil(() =>
    browser.execute((theme) => document.documentElement.dataset.theme === theme, theme),
  );
  await settleAnimations();
}
