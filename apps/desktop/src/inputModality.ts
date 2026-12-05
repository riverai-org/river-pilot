/** Keys that only modify another: pressing one alone moves no focus. */
const MODIFIERS = new Set(['Alt', 'Shift', 'Control', 'Meta', 'CapsLock', 'Fn']);

/**
 * Marks the root with how the user last interacted, so a focus ring on a
 * scroll container or other non-control focus target shows for keyboard
 * focus only. `:focus-visible` cannot say this in WebKit: on Linux it
 * matches a scripted focus that follows typing, and on macOS it stays off
 * when a key is pressed after a pointer focused the element.
 */
export function trackInputModality(root: HTMLElement = document.documentElement) {
  const pointer = () => {
    root.dataset.input = 'pointer';
  };
  const keyboard = (event: KeyboardEvent) => {
    if (MODIFIERS.has(event.key)) return;
    delete root.dataset.input;
  };
  document.addEventListener('pointerdown', pointer, true);
  document.addEventListener('keydown', keyboard, true);
  return () => {
    document.removeEventListener('pointerdown', pointer, true);
    document.removeEventListener('keydown', keyboard, true);
  };
}
