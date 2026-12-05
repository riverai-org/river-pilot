type Subscribe = (update: () => void) => Promise<() => void>;

/**
 * Reads native window state once subscribed and again after each event,
 * reporting only the answer to the newest query.
 */
export function watchWindow<T>(
  events: Subscribe[],
  read: () => Promise<T>,
  changed: (value: T) => void,
  failed: (error: unknown) => void,
) {
  let disposed = false;
  let revision = 0;
  const unlisten: (() => void)[] = [];
  const update = async () => {
    const current = ++revision;
    try {
      const value = await read();
      if (!disposed && current === revision) changed(value);
    } catch (error) {
      if (!disposed && current === revision) failed(error);
    }
  };
  // Keep each listener's cleanup as it registers, so one failed
  // subscription does not leave the others listening after disposal.
  const subscriptions = events.map((subscribe) =>
    subscribe(() => void update()).then((stop) => {
      if (disposed) stop();
      else unlisten.push(stop);
    }),
  );
  void Promise.all(subscriptions)
    .then(() => {
      if (!disposed) void update();
    })
    .catch((error: unknown) => {
      if (!disposed) failed(error);
    });
  return () => {
    disposed = true;
    for (const stop of unlisten) stop();
  };
}

/** macOS full screen, edge-to-edge full screen over the camera band, or neither. */
export type FullScreen = 'none' | 'native' | 'edge';

/** Where the window meets the display's shape, in points (`window_fit`). */
export type WindowFit = {
  corners: { left: number; right: number };
  fullScreen: FullScreen;
  /** The band beside the camera housing, while the window covers it. */
  band: { height: number; islandLeft: number; islandRight: number } | null;
};

type PlacedWindow = {
  onResized(update: () => void): Promise<() => void>;
  onMoved(update: () => void): Promise<() => void>;
};

/** How high above the window's bottom edge the status bar draws, in points. */
const STATUS_CONTENT_BOTTOM = 5;
/** Space kept between the status bar's content and a display corner. */
const CORNER_CLEARANCE = 10;

/**
 * The horizontal inset, in points, that keeps the status bar's content
 * inside a rounded display corner of `radius` points.
 */
export function cornerInset(radius: number) {
  if (radius <= STATUS_CONTENT_BOTTOM) return 0;
  const rise = radius - STATUS_CONTENT_BOTTOM;
  return Math.ceil(radius - Math.sqrt(radius * radius - rise * rise) + CORNER_CLEARANCE);
}

/** Space kept between the title bar's content and the camera housing. */
const ISLAND_CLEARANCE = 8;
/**
 * The Dynamic Island at rest hugs its camera housing: a pill a little wider
 * than the housing (67 pt beside a 59 pt housing on the MacBook Pro with
 * PROLED XDR Display) and 36 pt tall, centered in the band. A notch is its
 * own housing.
 */
const ISLAND_REST = { extraWidth: 8, height: 36 };

/**
 * The island as drawn at rest, in points: a pill camera's housing is less
 * than three times as wide as the band is tall; a notch is wider.
 */
export function islandBox(band: { height: number; islandLeft: number; islandRight: number }) {
  const housing = band.islandRight - band.islandLeft;
  const center = band.islandLeft + housing / 2;
  if (housing >= 3 * band.height) return { center, width: housing, height: band.height, top: 0 };
  const height = Math.min(ISLAND_REST.height, band.height);
  return {
    center,
    width: housing + ISLAND_REST.extraWidth,
    height,
    top: (band.height - height) / 2,
  };
}

/**
 * Follows how the window fits its display as it moves, resizes, and
 * changes full screen. Keeps on `root` the status bar's corner insets
 * (`--display-corner-left`, `--display-corner-right`) and, in edge-to-edge
 * full screen, the band the title bar fills (`--band-height`) and the room
 * left of the camera and beside it (`--island-left`, `--island-width`), all
 * in points; reports the full-screen mode to `changed`.
 */
export function watchWindowFit(
  window: PlacedWindow,
  read: () => Promise<WindowFit>,
  root: CSSStyleDeclaration,
  changed: (fullScreen: FullScreen) => void,
  failed: (error: unknown) => void,
) {
  return watchWindow(
    [(update) => window.onResized(update), (update) => window.onMoved(update)],
    read,
    ({ corners, fullScreen, band }) => {
      root.setProperty('--display-corner-left', `${cornerInset(corners.left)}px`);
      root.setProperty('--display-corner-right', `${cornerInset(corners.right)}px`);
      if (band) {
        root.setProperty('--band-height', `${band.height}px`);
        root.setProperty('--island-left', `${band.islandLeft - ISLAND_CLEARANCE}px`);
        root.setProperty(
          '--island-width',
          `${band.islandRight - band.islandLeft + 2 * ISLAND_CLEARANCE}px`,
        );
        const island = islandBox(band);
        root.setProperty('--island-center', `${island.center}px`);
        root.setProperty('--island-box-width', `${island.width}px`);
        root.setProperty('--island-box-height', `${island.height}px`);
        root.setProperty('--island-box-top', `${island.top}px`);
      }
      // Edge to edge on a display without a camera band (the window moved
      // to an external monitor) lays out like any other full screen.
      changed(fullScreen === 'edge' && !band ? 'native' : fullScreen);
    },
    failed,
  );
}
