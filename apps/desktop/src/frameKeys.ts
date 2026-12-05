import { listen } from '@tauri-apps/api/event';
import { report } from './report';

/**
 * A key pressed while the keyboard may be in a preview frame, as the host
 * hears it from the web view (`frame_keys.rs`) once the page has had it:
 * only one with the modifiers of a chord bound to `quote_selection`, as
 * `KeyboardEvent` fields. `code` is a letter or digit key's place on the
 * keyboard, which an Alt chord is matched by (`keys.ts`), and empty for
 * any other key.
 */
export const FRAME_PRESS_EVENT = 'river-pilot-frame-key';

export type FrameKey = {
  key: string;
  code: string;
  metaKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  repeat: boolean;
};

/** What each mounted preview frame does with a key pressed in it. */
const frames = new Map<HTMLIFrameElement, (event: KeyboardEvent) => void>();

/**
 * Gives `take` each key the host hears while the keyboard is in `frame`, a
 * frame that may run no scripts, as a `keydown` no listener of the window
 * has seen: WebKit runs none in such a frame, not even one the window adds.
 * Returns the cleanup.
 */
export function onFrameKey(frame: HTMLIFrameElement, take: (event: KeyboardEvent) => void) {
  frames.set(frame, take);
  return () => {
    if (frames.get(frame) === take) frames.delete(frame);
  };
}

/**
 * Hands `key` to the preview frame the keyboard is in. A key pressed
 * anywhere else reached the window's own listeners already, so it is left
 * to them. Returns whether a frame took it.
 */
export function deliverFrameKey(key: FrameKey): boolean {
  // The window's own document names the frame its active element while the
  // keyboard is in it.
  const frame = document.activeElement;
  const take = frame instanceof HTMLIFrameElement && frames.get(frame);
  if (!take) return false;
  take(
    new KeyboardEvent('keydown', {
      key: key.key,
      code: key.code,
      metaKey: key.metaKey,
      ctrlKey: key.ctrlKey,
      shiftKey: key.shiftKey,
      altKey: key.altKey,
      repeat: key.repeat,
      cancelable: true,
    }),
  );
  return true;
}

/** Hands each key the host hears to the preview frame the keyboard is in, until the returned function stops it. */
export function attachFrameKeys(): () => void {
  const stop = Promise.resolve()
    .then(() => listen<FrameKey>(FRAME_PRESS_EVENT, ({ payload }) => deliverFrameKey(payload)))
    .catch((error: unknown) => {
      void report(error);
      return undefined;
    });
  return () => {
    void stop
      .then((unlisten) => unlisten?.())
      .catch((error: unknown) => {
        void report(error);
      });
  };
}
