// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { trackInputModality } from '../src/inputModality';

let stop: () => void = () => {};
afterEach(() => stop());

it('marks pointer input until the next key press', () => {
  const root = document.documentElement;
  stop = trackInputModality(root);
  expect(root.dataset.input).toBeUndefined();
  document.body.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  expect(root.dataset.input).toBe('pointer');
  document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
  expect(root.dataset.input).toBeUndefined();
});

it('keeps pointer modality through a bare modifier key, and a real key ends it', () => {
  const root = document.documentElement;
  stop = trackInputModality(root);
  const reply = document.createElement('article');
  reply.tabIndex = -1;
  document.body.append(reply);
  reply.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  reply.focus();
  for (const key of ['Alt', 'Shift', 'Control', 'Meta', 'CapsLock', 'Fn']) {
    reply.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    expect(root.dataset.input, key).toBe('pointer');
  }
  reply.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
  expect(root.dataset.input).toBeUndefined();
  reply.remove();
});
