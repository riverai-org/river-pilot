import { listen } from '@tauri-apps/api/event';
import { report } from './report';

/** A touchpad pinch on Linux, as the host forwards it (`pinch.rs`). */
export const TOUCHPAD_PINCH_EVENT = 'river-pilot-touchpad-pinch';

export type TouchpadPinch = {
  phase: 'begin' | 'update' | 'end' | 'cancel';
  /** The scale since the fingers came down. */
  scale: number;
  /** The pointer, in the web view's own pixels. */
  x: number;
  y: number;
  /** The web view's width in those pixels: the page's `innerWidth` in them. */
  width: number;
};

const TYPES = {
  begin: 'gesturestart',
  update: 'gesturechange',
  end: 'gestureend',
  cancel: 'gestureend',
} as const;

/**
 * Replays touchpad pinches as the gesture events WebKit sends on macOS:
 * bubbling and cancelable, with the scale since the pinch began and the
 * pointer, at the element under the pointer where it began. WebKitGTK sends
 * the page none, so the host takes each pinch from WebKit (`pinch.rs`), and
 * what zooms on a Mac's pinch (`ZoomLightbox.tsx`) zooms on this one too.
 *
 * An element that leaves the page mid-pinch, such as an image the viewer
 * replaced, passes the rest of the pinch to its nearest ancestor still in
 * it, so the gesture still ends where it was followed. The host's pixels
 * become CSS pixels by the page's width (`innerWidth`), which takes in the
 * window's zoom and the desktop's font DPI alike. `at` finds the element
 * under a point.
 */
export function pinchReplayer(
  at: (x: number, y: number) => Element | null = (x, y) => document.elementFromPoint(x, y),
  pageWidth: () => number = () => window.innerWidth,
) {
  let path: Element[] = [];
  return (pinch: TouchpadPinch) => {
    const css = pinch.width > 0 ? pageWidth() / pinch.width : 1;
    const clientX = pinch.x * css;
    const clientY = pinch.y * css;
    if (pinch.phase === 'begin') {
      path = [];
      for (let element = at(clientX, clientY); element; element = element.parentElement)
        path.push(element);
    }
    const target = path.find((element) => element.isConnected);
    if (pinch.phase === 'end' || pinch.phase === 'cancel') path = [];
    if (!target) return;
    const event = new Event(TYPES[pinch.phase], { bubbles: true, cancelable: true });
    for (const [name, value] of Object.entries({
      scale: pinch.phase === 'begin' ? 1 : pinch.scale,
      rotation: 0,
      clientX,
      clientY,
    }))
      Object.defineProperty(event, name, { value });
    target.dispatchEvent(event);
  };
}

/** Replays the host's touchpad pinches until the returned function stops it. */
export function replayTouchpadPinches(): () => void {
  const replay = pinchReplayer();
  const stop = Promise.resolve()
    .then(() => listen<TouchpadPinch>(TOUCHPAD_PINCH_EVENT, ({ payload }) => replay(payload)))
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
