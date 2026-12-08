import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { hasCustomHeader, isWindows } from './keys';
import { report } from './report';

/**
 * A key pressed while the keyboard may be in a preview frame, as the host
 * hears it from the web view (`frame_keys.rs`) once the page has had it:
 * only one with the modifiers of a chord bound to `quote_selection` or
 * `find_in_chat` (plus displaced menu chords off macOS), as `KeyboardEvent`
 * fields. `code` is a letter or digit key's place on the keyboard, which an
 * Alt chord is matched by (`keys.ts`), and empty for any other key.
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
  /**
   * True on Windows when WebView2's `AcceleratorKeyPressed` consumed the native
   * event (`SetHandled(true)`) so browser defaults like `Ctrl+R` reload never
   * fire; `deliverFrameKey` then dispatches the event once even outside preview iframes.
   */
  handled?: boolean;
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
export function deliverFrameKey(
  key: FrameKey,
  shouldForward?: (event: KeyboardEvent) => boolean,
): boolean {
  const event = new KeyboardEvent('keydown', {
    key: key.key,
    code: key.code,
    metaKey: key.metaKey,
    ctrlKey: key.ctrlKey,
    shiftKey: key.shiftKey,
    altKey: key.altKey,
    repeat: key.repeat,
    bubbles: true,
    cancelable: true,
  });
  // The window's own document names the frame its active element while the
  // keyboard is in it.
  const frame = document.activeElement;
  const take = frame instanceof HTMLIFrameElement && frames.get(frame);
  if (take) {
    take(event);
    // Forward approved chords (such as `find_in_chat`, plus displaced menu shortcuts
    // on Linux/Windows where there is no native OS menu bar) up to window listeners.
    if (!event.defaultPrevented && (shouldForward?.(event) || (hasCustomHeader() && key.handled))) {
      window.dispatchEvent(event);
    }
    return true;
  }
  // On Windows, a displaced menu chord intercepted with `SetHandled(true)` did not
  // reach DOM listeners natively; dispatch it once on the focused non-iframe element
  // (or directly on `window` when focus is inside an unregistered iframe or detached)
  // so top-level handlers always receive it without double-firing.
  if (key.handled) {
    const target =
      frame instanceof Element && frame.isConnected && !(frame instanceof HTMLIFrameElement)
        ? frame
        : window;
    target.dispatchEvent(event);
    return true;
  }
  return false;
}

/** Hands each key the host hears to the preview frame the keyboard is in, until the returned function stops it. */
export function attachFrameKeys(shouldForward?: (event: KeyboardEvent) => boolean): () => void {
  let active = true;
  let notifiedReady = false;
  const windows = isWindows();
  const stop = Promise.resolve()
    .then(() =>
      listen<FrameKey>(FRAME_PRESS_EVENT, ({ payload }) => deliverFrameKey(payload, shouldForward)),
    )
    .then((unlisten) => {
      if (!active) {
        unlisten();
        return undefined;
      }
      if (windows) {
        notifiedReady = true;
        void invoke('set_frame_keys_ready', { ready: true }).catch((error: unknown) => {
          void report(error);
        });
      }
      return unlisten;
    })
    .catch((error: unknown) => {
      void report(error);
      return undefined;
    });
  return () => {
    active = false;
    if (notifiedReady) {
      notifiedReady = false;
      void invoke('set_frame_keys_ready', { ready: false }).catch((error: unknown) => {
        void report(error);
      });
    }
    void stop
      .then((unlisten) => unlisten?.())
      .catch((error: unknown) => {
        void report(error);
      });
  };
}
