import assert from 'node:assert/strict';
import { browser } from '@wdio/globals';

export async function startLayoutFrames(selectors) {
  await browser.execute((selectors) => {
    const samples = Object.fromEntries(selectors.map((selector) => [selector, []]));
    window.layoutFrames = samples;
    const deadline = window.performance.now() + 10000;
    const sample = () => {
      for (const [selector, frames] of Object.entries(samples)) {
        if (frames.length === 30) continue;
        const element = document.querySelector(selector);
        if (!element) continue;
        const { x, y, width, height } = element.getBoundingClientRect();
        frames.push({ x, y, width, height });
      }
      if (
        Object.values(samples).some((frames) => frames.length < 30) &&
        window.performance.now() < deadline
      )
        window.requestAnimationFrame(sample);
    };
    window.requestAnimationFrame(sample);
  }, selectors);
}

export async function assertStableLayoutFrames() {
  await browser.waitUntil(() =>
    browser.execute(() =>
      Object.values(window.layoutFrames).every((frames) => frames.length === 30),
    ),
  );
  const samples = await browser.execute(() => window.layoutFrames);
  const movement = {};
  for (const [selector, frames] of Object.entries(samples)) {
    const first = frames[0];
    movement[selector] = Math.max(
      ...frames.flatMap((frame) =>
        Object.keys(first).map((key) => Math.abs(frame[key] - first[key])),
      ),
    );
    assert.ok(
      movement[selector] < 1,
      `${selector} moved after its first frame: ${JSON.stringify(frames)}`,
    );
  }
  process.stdout.write(
    `First 30 layout frames, maximum change in pixels: ${JSON.stringify(movement)}\n`,
  );
}
