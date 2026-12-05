/**
 * The colour of the warp the open thread is in, for the stylesheet
 * (`--sortie-open-warp` on the root, and `data-sortie-open-warp` while there
 * is one): the message box is its thread's warp's, as that warp's box in the
 * thread list is (sortie.css).
 *
 * It is read from what the window already shows, the warp's name before the
 * thread's in the title bar, which is set in that colour, and it is read
 * again only when the title bar changes. A thread in no warp has no such
 * name, and the message box keeps the theme's own colours.
 */
let stop: (() => void) | undefined;

export function stopOpenWarp() {
  stop?.();
  stop = undefined;
}

export function startOpenWarp() {
  if (stop) return;
  const root = document.documentElement;
  let watched: Element | null = null;
  let timer = 0;
  let tries = 0;
  const read = () => {
    const name = watched?.querySelector<HTMLElement>('.title-warp');
    // As it was given, so a colour that follows the theme's mode goes on following it.
    const color = name ? name.style.color || getComputedStyle(name).color : '';
    if (color) {
      root.style.setProperty('--sortie-open-warp', color);
      root.dataset.sortieOpenWarp = '';
    } else {
      root.style.removeProperty('--sortie-open-warp');
      delete root.dataset.sortieOpenWarp;
    }
  };
  const watch = new MutationObserver(read);
  // The title bar is there for as long as the window is, once it is there at all.
  const find = () => {
    watched = document.querySelector('.title-bar');
    if (!watched) {
      if (++tries < 40) timer = window.setTimeout(find, 250);
      return;
    }
    watch.observe(watched, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: true,
      attributeFilter: ['style', 'class'],
    });
    read();
  };
  find();
  stop = () => {
    window.clearTimeout(timer);
    watch.disconnect();
    root.style.removeProperty('--sortie-open-warp');
    delete root.dataset.sortieOpenWarp;
  };
}
