import { askedByUser, onFleetNews, type FleetNews } from './fleet';
import { sortieSound } from './sound';

/**
 * Sortie's cues. The console sounds sparingly, so that a sound is worth
 * hearing. It clicks when the user sends, opens a thread or a page, or
 * presses a button that answers something, and at no other press. Of the
 * fleet's news (`onFleetNews`) it says the open thread's: that it has finished
 * what the user asked of it (and not what another agent's report or request set
 * it to), that it now waits on the user, that it has failed. Of every other
 * thread it says only what wants the user, a wait or a failure, and each of
 * those at most once in a while however many threads say it at once; another
 * thread finishing is the list's to show. Nothing sounds for the work itself.
 *
 * A window makes no sound until the user has touched it, so a press is also
 * what starts the audio. The speaker beside the status bar's pin
 * (`SoundToggle`) turns all of it off.
 */

/** What clicks when pressed: a thread, a page, and a button that answers or commits. */
const PRESSES =
  '.thread-row, .sidebar-actions button, button.primary, .approval-card button, ' +
  '.decision-dock button, .question-option';
/** How long another thread's news of one kind keeps the next of that kind quiet. */
const QUIET_MS = 20_000;
/** No two pieces of news sound closer together than this. */
const APART_MS = 1500;

let stop: (() => void) | undefined;

export function stopCues() {
  stop?.();
  stop = undefined;
}

export function startCues() {
  if (stop) return;
  const press = (event: Event) => {
    sortieSound.unlock();
    const target = event.target instanceof Element ? event.target : null;
    if (!target) return;
    if (target.closest('.composer .send')) sortieSound.play('send');
    else if (target.closest(PRESSES)) sortieSound.play('select');
  };
  document.addEventListener('pointerdown', press, true);
  const said = new Map<FleetNews, number>();
  let last = -1e9;
  const unhear = onFleetNews((news, id) => {
    if (news === 'launch') return;
    // A reply is said only where it answers the user's own prompt: a thread that an agent's
    // report or request set to work, the open one too, finishes without a sound.
    if (news === 'done' && !askedByUser(id)) return;
    const now = performance.now();
    const open =
      document.querySelector<HTMLElement>('.sidebar .thread-row.selected')?.dataset.thread === id;
    if (!open) {
      if (news === 'done') return;
      if (now - (said.get(news) ?? -1e9) < QUIET_MS) return;
    }
    if (now - last < APART_MS) return;
    last = now;
    if (!open) said.set(news, now);
    sortieSound.play(news === 'done' ? 'done' : news === 'hold' ? 'alert' : 'fail');
  });
  stop = () => {
    document.removeEventListener('pointerdown', press, true);
    unhear();
    sortieSound.stop();
  };
}
