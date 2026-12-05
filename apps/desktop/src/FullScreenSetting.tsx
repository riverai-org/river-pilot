import { useState } from 'react';
import { SettingsMore } from './settingsSearch';
import { setEdgeToEdgeFullScreen, useEdgeToEdgeFullScreen } from './fullScreenPreference';

export function FullScreenSetting({ fail }: { fail(error: unknown): void }) {
  const saved = useEdgeToEdgeFullScreen();
  // Shows a change at once; the saved value takes over once the window has it.
  const [pending, setPending] = useState<boolean>();
  const edge = pending ?? saved;
  return (
    <>
      <label className="check">
        <input
          type="checkbox"
          checked={edge}
          aria-describedby="full-screen-description"
          onChange={(event) => {
            const enabled = event.target.checked;
            setPending(enabled);
            setEdgeToEdgeFullScreen(enabled)
              .catch(fail)
              .finally(() => setPending(undefined));
          }}
        />
        <span>Use the area around the camera in full screen</span>
      </label>
      <p className="muted" id="full-screen-description">
        On a Mac with a camera notch, full screen covers the whole display, title bar beside the
        camera.
      </p>
      <SettingsMore>
        <p className="muted">
          Full screen stays on the current desktop; the menu bar and Dock stay hidden until you
          leave it, and menu shortcuts still work. Off, full screen is macOS full screen in its own
          Space. Saved on this device; applies the next time you enter full screen.
        </p>
      </SettingsMore>
    </>
  );
}
