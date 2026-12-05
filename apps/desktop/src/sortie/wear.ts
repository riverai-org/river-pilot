import { invoke } from '@tauri-apps/api/core';
import { markSortieFace } from './face';
import { onVersion, sortieVersion, wearVersion } from './version';

/**
 * Sortie is a theme with displays of its own, behind the conversation and on
 * the Overview, and sounds to go with them. All of it is the theme's weight to
 * carry: it is loaded the first time the window wears Sortie, and a window in
 * any other theme never fetches it.
 *
 * Which of it runs depends on the version worn (`version.ts`): the display
 * behind the conversation is the default version's and the full one's, and
 * the rest is every version's.
 */
let worn = false;
let unversion: (() => void) | undefined;

function run() {
  void Promise.all([
    import('./console'),
    import('./cues'),
    import('./fleet'),
    import('./versions'),
    import('./egg'),
    import('./launches'),
    import('./openWarp'),
  ])
    .then(
      ([
        { startConsole, stopConsole },
        { startCues, stopCues },
        { startFleet, stopFleet },
        { startVersions, stopVersions },
        { startEgg, stopEgg },
        { startLaunches, stopLaunches },
        { startOpenWarp, stopOpenWarp },
      ]) => {
        if (!worn) {
          stopOpenWarp();
          stopLaunches();
          stopEgg();
          stopVersions();
          stopCues();
          stopConsole();
          stopFleet();
          return;
        }
        const version = sortieVersion();
        startFleet();
        startCues();
        startVersions();
        startEgg();
        startLaunches();
        startOpenWarp();
        if (version !== 'calm') startConsole();
        else stopConsole();
      },
    )
    // A window that cannot load them is Sortie without its displays.
    .catch(() => undefined);
}

/**
 * The Dock wears the theme's own icon while a window wears the theme, and the app's own again
 * when it comes off (`dock_icon.rs`). Only a window with a host behind it has a Dock to ask, and
 * a host that cannot change its icon leaves it as it is.
 */
export function wearDockIcon(on: boolean) {
  if (!('__TAURI_INTERNALS__' in window)) return;
  void invoke('set_dock_icon', { theme: on ? 'sortie' : null }).catch(() => undefined);
}

export function wearSortie(on: boolean) {
  if (on === worn) return;
  worn = on;
  wearDockIcon(on);
  wearVersion(on);
  if (on) {
    markSortieFace();
    unversion ??= onVersion(run);
  } else {
    unversion?.();
    unversion = undefined;
  }
  run();
}
