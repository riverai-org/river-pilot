import { imeKey, resolve } from './keys';
import { ranVia, trackCommand } from './usage';
import type { Config } from './types';

export type NavigationDirection = 'back' | 'forward';

export function attachNavigationInputs(
  window: Window,
  go: (direction: NavigationDirection) => boolean,
  config: Config,
): () => void {
  const keydown = (event: KeyboardEvent) => {
    const direction = keyboardNavigationDirection(event, config);
    if (!direction) return;
    event.preventDefault();
    // Nowhere to go back or forward to: nothing runs, and nothing counts.
    if (go(direction))
      trackCommand(direction === 'back' ? 'navigate_back' : 'navigate_forward', ranVia(event));
  };
  window.addEventListener('keydown', keydown);
  return () => window.removeEventListener('keydown', keydown);
}

export function keyboardNavigationDirection(
  event: KeyboardEvent,
  config: Config,
): NavigationDirection | undefined {
  if (event.defaultPrevented || event.repeat || imeKey(event)) return undefined;
  const action = resolve(config, event)?.action;
  if (action === 'navigate_back') return 'back';
  if (action === 'navigate_forward') return 'forward';
  return undefined;
}
