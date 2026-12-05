import { listen } from '@tauri-apps/api/event';
import keybindings from './keybindings.json';
import { send } from './keys';
import type { KeyAction } from './types';

/**
 * Runs the shortcut actions the menu bar sends. An item of the View and Go
 * menus names its action in `keybindings.json`, and the window does what the
 * action's shortcut does.
 */
export function attachMenuBar() {
  const listener = listen<string>('river-pilot-menu-action', ({ payload }) => {
    // The handler that runs the action reports it, as started from the menu.
    if (payload in keybindings) send(payload as KeyAction);
  });
  return () => {
    void listener.then((stop) => stop());
  };
}
