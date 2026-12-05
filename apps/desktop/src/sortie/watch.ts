/**
 * Watching the display: the conversation's text is put out of the way
 * (sortie.css, by `data-sortie-watch` on the root: small, in the box the
 * figure's picture was in), the message box stays, and the figure behind is
 * drawn at its full strength (`console.ts`). It is
 * turned on by a press on the small picture of the figure among the readouts
 * (`console.ts`), or, where the pane has no room for that, from the title bar
 * (`versions.ts`), and is never saved: Escape, the
 * same button again, another thread, the calm version or the theme coming off
 * all end it, so no window is left without its text.
 */
const listeners = new Set<() => void>();

export const sortieWatching = () => 'sortieWatch' in document.documentElement.dataset;

const ended = (event: KeyboardEvent) => {
  if (event.key !== 'Escape') return;
  event.stopPropagation();
  setWatch(false);
};

/** The thread pane a press is in, and whose it is where the pane says. */
const paneOf = (target: EventTarget | null) =>
  target instanceof Element ? target.closest<HTMLElement>('main.conversation .thread-pane') : null;

/**
 * Whether a press is in a thread pane other than the watched thread's: the other pane of a
 * split, whose text, boxes and buttons are its own, and a press on which ends the watch.
 */
export function onOtherPane(target: EventTarget | null, watched: string | undefined) {
  const thread = paneOf(target)?.dataset.paneThread;
  return watched !== undefined && thread !== undefined && thread !== watched;
}

/**
 * Whether a press is on the display itself: in the watched thread's pane, and not on the message
 * box or the header. A page in the conversation's place is not the display, nor is the other
 * pane of a split.
 */
export const onDisplay = (target: EventTarget | null, watched?: string) =>
  target instanceof Element &&
  paneOf(target) !== null &&
  !onOtherPane(target, watched) &&
  target.closest('.conversation-dock, .thread-header') === null;

export function setWatch(on: boolean) {
  if (on === sortieWatching()) return;
  const root = document.documentElement;
  if (on) {
    root.dataset.sortieWatch = '';
    document.addEventListener('keydown', ended, true);
  } else {
    delete root.dataset.sortieWatch;
    document.removeEventListener('keydown', ended, true);
  }
  for (const listener of listeners) listener();
}

export function onWatch(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** A press on either of its buttons: on if it was off, off if it was on. */
export function toggleWatch() {
  setWatch(!sortieWatching());
}
