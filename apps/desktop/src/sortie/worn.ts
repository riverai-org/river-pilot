import { useSyncExternalStore } from 'react';

function watch(changed: () => void) {
  const observer = new MutationObserver(changed);
  observer.observe(document.documentElement, { attributeFilter: ['data-palette'] });
  return () => observer.disconnect();
}
const worn = () => document.documentElement.dataset.palette === 'sortie';

/** Whether the window wears Sortie now: chosen, or shown while a tile is pointed at. */
export function useWearsSortie() {
  return useSyncExternalStore(watch, worn);
}
