import { useState } from 'react';
import { sortieSound } from './sound';

/**
 * Sortie's sounds, on or off: a speaker at the foot of the window, beside the
 * status bar's pin. The choice is the sound module's own and is saved on this
 * device; turning them on says so with a click, the one moment a sound
 * answers a press that is not otherwise one of its own.
 */
export default function SoundToggle() {
  const [on, setOn] = useState(() => sortieSound.enabled());
  return (
    <button
      className="status-sound"
      aria-label="Sounds"
      aria-pressed={on}
      title={on ? 'Sounds are on. Click to silence them.' : 'Sounds are off. Click to hear them.'}
      onClick={() => {
        sortieSound.setEnabled(!on);
        setOn(!on);
        if (!on) {
          sortieSound.unlock();
          sortieSound.play('select');
        }
      }}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <path d="M4 9.5h3.5l4.5-4v13l-4.5-4H4z" />
        {on ? (
          <path d="M15.5 9.2a4 4 0 0 1 0 5.6M18.2 6.6a7.6 7.6 0 0 1 0 10.8" />
        ) : (
          <path d="m16 9.5 5 5m0-5-5 5" />
        )}
      </svg>
    </button>
  );
}
