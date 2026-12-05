import { MARK_URL } from './assets';
import { sortieSound } from './sound';

/**
 * The build's mark, where a build carries one (`assets.ts`), is no part of the
 * window: it is there for whoever finds it. Three quick clicks on Sortie's own
 * tile in Settings bring it up over the window, on the black it was drawn to
 * be seen on, with the sound of a console coming on if sounds are on. It goes
 * by itself in a few seconds, or at the next click or Escape.
 *
 * It listens for clicks and takes none: every click still does what it did.
 * A build without the picture has nothing to find, and nothing listens.
 */

/** How many clicks on the tile, and within how long of each other. */
const CLICKS = 3;
const WITHIN_MS = 1600;
/** How long it stays, which is also how long its showing is drawn out (sortie.css). */
const SHOWN_MS = 5200;

let stop: (() => void) | undefined;

export function stopEgg() {
  stop?.();
  stop = undefined;
}

export function startEgg() {
  if (stop || !MARK_URL) return;
  const url = MARK_URL;
  const clicks: number[] = [];
  let shown: HTMLElement | undefined;
  let timer = 0;
  const away = () => {
    window.clearTimeout(timer);
    shown?.remove();
    shown = undefined;
  };
  const show = () => {
    away();
    const plate = document.createElement('div');
    plate.className = 'sortie-egg';
    plate.setAttribute('aria-hidden', 'true');
    const mark = document.createElement('img');
    mark.src = url;
    mark.alt = '';
    mark.draggable = false;
    plate.append(mark);
    document.body.append(plate);
    shown = plate;
    sortieSound.play('boot');
    timer = window.setTimeout(away, SHOWN_MS);
  };
  const clicked = (event: MouseEvent) => {
    if (shown) {
      away();
      return;
    }
    const tile = event.target instanceof Element ? event.target.closest('.theme-tile') : null;
    if (!tile?.querySelector(".theme-swatch[data-palette='sortie']")) {
      clicks.length = 0;
      return;
    }
    const now = performance.now();
    clicks.push(now);
    while (now - clicks[0] > WITHIN_MS) clicks.shift();
    if (clicks.length < CLICKS) return;
    clicks.length = 0;
    show();
  };
  const keyed = (event: KeyboardEvent) => {
    if (shown && event.key === 'Escape') away();
  };
  window.addEventListener('click', clicked, true);
  window.addEventListener('keydown', keyed, true);
  stop = () => {
    window.removeEventListener('click', clicked, true);
    window.removeEventListener('keydown', keyed, true);
    away();
  };
}
