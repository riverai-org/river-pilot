import { chooseVersion, onVersion, sortieVersion, VERSIONS, type Version } from './version';
import { onWatch, setWatch, sortieWatching, toggleWatch } from './watch';

/**
 * The version tabs: a small strip in the title bar, at its right, to move
 * between the versions of Sortie (`version.ts`), and after them a button to
 * watch the display with the text out of its way (`watch.ts`). It stands over the window
 * rather than in the title bar's own markup, and is there only while the
 * theme is worn.
 */
let stop: (() => void) | undefined;

export function stopVersions() {
  stop?.();
  stop = undefined;
}

export function startVersions() {
  if (stop) return;
  const strip = document.createElement('div');
  strip.className = 'sortie-versions';
  strip.setAttribute('role', 'tablist');
  strip.setAttribute('aria-label', 'Genesis version');
  const choose = (id: Version) => {
    chooseVersion(id);
  };
  const tabs = VERSIONS.map(({ id, name, about }) => {
    const tab = document.createElement('button');
    tab.type = 'button';
    tab.textContent = name;
    tab.title = about;
    tab.setAttribute('role', 'tab');
    tab.addEventListener('click', () => choose(id));
    strip.append(tab);
    return [id, tab] as const;
  });
  // The display alone, the text out of its way: the button for it where the pane has no room for
  // the picture that is pressed for it otherwise (sortie.css). The calm version has no display
  // to watch.
  const watch = document.createElement('button');
  watch.type = 'button';
  watch.className = 'sortie-watch';
  watch.setAttribute('aria-label', 'Watch the display');
  watch.innerHTML =
    '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12Z"/><circle cx="12" cy="12" r="2.8"/></svg>';
  watch.addEventListener('click', toggleWatch);
  strip.append(watch);
  const mark = () => {
    const worn = sortieVersion();
    for (const [id, tab] of tabs) tab.setAttribute('aria-selected', String(id === worn));
    if (worn === 'calm') setWatch(false);
    const on = sortieWatching();
    watch.hidden = worn === 'calm';
    watch.setAttribute('aria-pressed', String(on));
    watch.title = on ? 'Bring the text back (Esc)' : 'Hide the text and watch the display';
  };
  mark();
  const unversion = onVersion(mark);
  const unwatched = onWatch(mark);
  const unwatch = () => {
    unversion();
    unwatched();
    setWatch(false);
  };
  document.body.append(strip);

  // The title bar's right side keeps room for the strip ahead of its own buttons (sortie.css,
  // by the width said here), and the strip is put over that room, so it covers none of them.
  const root = document.documentElement;
  let side: Element | null = null;
  let soon = 0;
  const watchSide = new MutationObserver(() => schedule());
  // The strip's own width changes as its eye comes and goes (console.ts says when, on the root),
  // and with the version: its room and its place are worked out again each time.
  const watchEye = new MutationObserver(() => schedule());
  watchEye.observe(root, { attributeFilter: ['data-sortie-eye', 'data-sortie-version'] });
  const sized =
    typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(() => schedule());
  const place = () => {
    soon = 0;
    if (!side?.isConnected) {
      watchSide.disconnect();
      sized?.disconnect();
      sized?.observe(strip);
      side = document.querySelector('.title-bar > .title-side.end');
      if (side) {
        watchSide.observe(side, { childList: true, subtree: true });
        sized?.observe(side);
      }
    }
    const wide = strip.offsetWidth;
    root.style.setProperty('--sortie-versions-wide', `${wide}px`);
    const first = side?.firstElementChild;
    if (!side || !first) {
      strip.style.left = '';
      strip.style.right = '';
      strip.style.top = '';
      return;
    }
    const bar = side.getBoundingClientRect();
    // The room is the first thing in that side, a gap before its first button.
    const gap = parseFloat(getComputedStyle(side).columnGap) || 0;
    const left = Math.max(bar.left, first.getBoundingClientRect().left - gap - wide);
    strip.style.left = `${left}px`;
    strip.style.right = 'auto';
    strip.style.top = `${bar.top + (bar.height - strip.offsetHeight) / 2}px`;
  };
  function schedule() {
    if (!soon) soon = window.requestAnimationFrame(place);
  }
  // The title bar may not be drawn yet, and is drawn again when the window's layout changes.
  const looking = window.setInterval(() => {
    if (!side?.isConnected) schedule();
  }, 500);
  window.addEventListener('resize', schedule);
  place();

  stop = () => {
    unwatch();
    window.clearInterval(looking);
    window.cancelAnimationFrame(soon);
    window.removeEventListener('resize', schedule);
    watchSide.disconnect();
    watchEye.disconnect();
    sized?.disconnect();
    root.style.removeProperty('--sortie-versions-wide');
    strip.remove();
  };
}
