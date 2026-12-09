import { lazy, type ReactNode, Suspense, useState } from 'react';
import { useWearsSortie } from './sortie/worn';
import { storedPreference } from './storedPreference';

/** Stroke-based pushpin path in a 24×24 box, shared between the status dock and outline pin. */
export const PIN_STROKE_PATH = 'M8 3h8M10 3v6.5L6.5 13v2h11v-2L14 9.5V3M12 15v6';

/** Sortie's speaker, which only a window wearing Sortie loads. */
const SoundToggle = lazy(() => import('./sortie/SoundToggle'));

/** Whether the status bar keeps its row or waits behind its pin, saved on this device. */
const statusBarPin = storedPreference<'pinned' | 'unpinned'>('river-pilot-status-bar', (saved) =>
  saved === 'unpinned' ? 'unpinned' : 'pinned',
);

/**
 * The status bar's row, with a pin at its right end that stays in one place. Unpinned, the bar
 * gives its row to the panes and only the pin remains, as a tab on the window's bottom edge;
 * pointing at the tab slides the bar up over the panes until the pointer leaves both. The click
 * that unpins hides the bar at once: it comes back only once the pointer or focus has left the
 * pin and returned.
 */
export function StatusDock({ children }: { children: ReactNode }) {
  const pinned = statusBarPin.use() === 'pinned';
  const [resting, setResting] = useState(false);
  const sortie = useWearsSortie();
  return (
    <div
      className="status-dock"
      data-pinned={pinned ? 'true' : 'false'}
      data-resting={resting ? 'true' : undefined}
      onPointerLeave={() => setResting(false)}
      onBlur={() => setResting(false)}
    >
      {children}
      {sortie && (
        <Suspense fallback={null}>
          <SoundToggle />
        </Suspense>
      )}
      <button
        className="status-pin"
        aria-label="Pin status bar"
        aria-pressed={pinned}
        title={pinned ? 'Hide the status bar until you point here' : 'Keep the status bar shown'}
        onClick={() => {
          setResting(pinned);
          statusBarPin.set(pinned ? 'unpinned' : 'pinned');
        }}
      >
        <svg viewBox="0 0 24 24" aria-hidden="true">
          <path d={PIN_STROKE_PATH} transform={pinned ? undefined : 'rotate(45 12 12)'} />
        </svg>
      </button>
    </div>
  );
}
