import { onFleetNews } from './fleet';

/**
 * A thread that has just gone to work is marked in the thread list for a few
 * seconds (`data-sortie-launch` on its row), for the line the stylesheet runs
 * under it: in the quieter versions a line is for a launch and for the open
 * thread, not for every thread at work (sortie.css).
 *
 * The mark is only for the eye. It is put on the row the list already has,
 * and a row the list does not show has none.
 */
const SHOWN_MS = 6000;

let stop: (() => void) | undefined;

const rowOf = (id: string) =>
  document.querySelector<HTMLElement>(`.sidebar .thread-row[data-thread="${CSS.escape(id)}"]`);

export function stopLaunches() {
  stop?.();
  stop = undefined;
}

export function startLaunches() {
  if (stop) return;
  const timers = new Map<string, number>();
  const unmark = (id: string) => {
    window.clearTimeout(timers.get(id));
    timers.delete(id);
    const row = rowOf(id);
    if (row) delete row.dataset.sortieLaunch;
  };
  const unhear = onFleetNews((news, id) => {
    if (news !== 'launch') {
      if (timers.has(id)) unmark(id);
      return;
    }
    const row = rowOf(id);
    if (!row) return;
    window.clearTimeout(timers.get(id));
    row.dataset.sortieLaunch = '';
    timers.set(
      id,
      window.setTimeout(() => unmark(id), SHOWN_MS),
    );
  });
  stop = () => {
    unhear();
    for (const id of [...timers.keys()]) unmark(id);
  };
}
