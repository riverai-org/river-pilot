import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type Key,
  type ReactNode,
  type RefObject,
} from 'react';
import { imeKey } from './keys';
import { Lightbox } from './Lightbox';
import {
  clamp,
  fit,
  notched,
  panBy,
  scaleLimits,
  zoomAt,
  type Point,
  type Size,
  type View,
} from './zoomPan';

/** One step of the zoom buttons and keys. */
const STEP = 1.25;
/** Line and page wheel deltas, in pixels. */
const LINE = 16;

/** WebKit's trackpad and touch pinch event. */
type GestureEvent = Event & { scale: number; clientX: number; clientY: number };

/**
 * The view of one image in its viewport. Input changes the view at once; the
 * image is placed at most once a frame, without a React render.
 */
/**
 * The size CSS gives a picture that has none of its own. A loaded image that
 * reports no size, as an SVG may, is laid out at this one: it is shown, and
 * zooms, where it would otherwise never be placed.
 */
const SIZELESS: Size = { width: 300, height: 150 };

/** The size of a loaded image: the one it reports, or the one CSS gives an image without any. */
function loadedSize({ naturalWidth: width, naturalHeight: height }: HTMLImageElement): Size {
  return width > 0 && height > 0 ? { width, height } : SIZELESS;
}

class Zoom {
  view: View = { scale: 1, x: 0, y: 0 };
  viewport: Size = { width: 0, height: 0 };
  natural?: Size;
  fitted = true;
  private image?: HTMLImageElement;
  private frame = 0;

  constructor(
    /** The largest scale the fitted view takes, relative to the natural size. */
    private readonly fitLimit: number,
    private readonly report: (scale: number, fitted: boolean) => void,
  ) {}

  private place(view: View, fitted: boolean) {
    const natural = this.natural;
    if (!natural || this.viewport.width <= 0 || this.viewport.height <= 0) return;
    this.fitted = fitted;
    this.view = fitted
      ? fit(this.viewport, natural, this.fitLimit)
      : clamp(view, this.viewport, natural);
    this.frame ||= requestAnimationFrame(() => {
      this.frame = 0;
      this.paint();
    });
  }

  private paint() {
    const { image, natural } = this;
    // The image was replaced by one whose size is not known yet.
    if (!image || !natural) return;
    const { scale, x, y } = this.view;
    // Layout size, not a scale transform, so the SVG rasterizes sharp at every zoom.
    Object.assign(image.style, {
      width: `${natural.width * scale}px`,
      height: `${natural.height * scale}px`,
      transform: `translate(${x}px, ${y}px)`,
    });
    image.dataset.placed = '';
    this.report(scale, this.fitted);
  }

  private center(): Point {
    return { x: this.viewport.width / 2, y: this.viewport.height / 2 };
  }

  /**
   * Places `image` from now on, fitted. It is `natural` in size, or its own
   * size once it has loaded.
   */
  show(image: HTMLImageElement, natural?: Size) {
    this.image = image;
    this.natural = undefined;
    this.fitted = true;
    if (natural) this.load(natural);
    // An image with no source is complete too, and has nothing to place.
    else if (image.complete && image.getAttribute('src')) this.load(loadedSize(image));
  }

  /** Whether the image runs past the viewport along `side`, so there is more of it to pan to. */
  overflows(side: keyof Size) {
    return !!this.natural && this.natural[side] * this.view.scale > this.viewport[side] + 0.5;
  }

  resize(viewport: Size) {
    this.viewport = viewport;
    this.place(this.view, this.fitted);
  }

  load(natural: Size) {
    if (natural.width <= 0 || natural.height <= 0) return;
    this.natural = natural;
    this.place(this.view, this.fitted);
  }

  fit() {
    this.place(this.view, true);
  }

  zoomTo(scale: number, point = this.center()) {
    if (!this.natural) return;
    this.place(zoomAt(this.view, scale, point, this.viewport, this.natural), false);
  }

  zoomBy(factor: number, point = this.center()) {
    this.zoomTo(this.view.scale * factor, point);
  }

  /** Zooms in twice around `point`, or fits again from the largest zoom. */
  step(point: Point) {
    if (!this.natural) return;
    if (this.view.scale >= scaleLimits(this.viewport, this.natural).max - 1e-9) this.fit();
    else this.zoomBy(2, point);
  }

  panBy(dx: number, dy: number) {
    if (!this.natural) return;
    this.place(panBy(this.view, dx, dy, this.viewport, this.natural), false);
  }

  dispose() {
    cancelAnimationFrame(this.frame);
  }
}

/**
 * A lightbox that shows one image fitted to its pane, with zoom (buttons,
 * keys, pinch, a mouse wheel, Ctrl/Cmd+scroll, double-click) and pan (drag,
 * two-finger scroll, arrows).
 */
export function ZoomLightbox({
  className,
  label,
  closeLabel,
  anchor,
  src,
  size,
  imageKey,
  fitLimit = Infinity,
  alt,
  actions,
  copy,
  step,
  close,
}: {
  className: string;
  label: string;
  closeLabel: string;
  anchor: RefObject<Element | null>;
  src: string;
  /** The image's intrinsic size, when its `naturalWidth` is not: WebKit reports an SVG image's laid-out size. */
  size?: Size;
  /**
   * Changes when another image takes the place of the one shown; that image
   * starts fitted. A new `src` under the same key keeps the view, as when a
   * diagram is drawn again for another theme.
   */
  imageKey?: Key;
  /**
   * The largest scale the fitted view takes, relative to the natural size: 1
   * for a picture, which only blurs when enlarged to fill the pane. Zooming in
   * goes past it.
   */
  fitLimit?: number;
  alt: string;
  /** More header actions, before the zoom controls. */
  actions?: ReactNode;
  /** Copies the image, on Cmd/Ctrl+C. */
  copy?: () => void;
  /**
   * Shows the previous (-1) or next (1) image of a series, on the Left and
   * Right arrow keys while there is nothing to pan to on that side.
   */
  step?: (by: -1 | 1) => void;
  close(): void;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const image = useRef<HTMLImageElement>(null);
  const zoom = useRef<Zoom>(null);
  const [percent, setPercent] = useState<number>();
  const [fitted, setFitted] = useState(true);
  const sized = useRef(size);
  const limit = useRef(fitLimit);
  const steps = useRef(false);
  useLayoutEffect(() => {
    steps.current = step !== undefined;
  }, [step]);

  useEffect(() => {
    const element = viewport.current!;
    const controller = new Zoom(limit.current, (scale, fitted) => {
      setPercent(Math.round(scale * 100));
      setFitted(fitted);
    });
    zoom.current = controller;
    const measure = () =>
      controller.resize({ width: element.clientWidth, height: element.clientHeight });
    measure();
    controller.show(image.current!, sized.current);
    const observer = new ResizeObserver(measure);
    observer.observe(element);

    const point = (event: { clientX: number; clientY: number }): Point => {
      const box = element.getBoundingClientRect();
      return { x: event.clientX - box.left, y: event.clientY - box.top };
    };

    // A trackpad pinch in WebKit; touch pinches go through pointer events.
    const pointers = new Map<number, Point>();
    let gesture: number | undefined;
    const gestureStart = (event: Event) => {
      event.preventDefault();
      gesture = pointers.size ? undefined : controller.view.scale;
    };
    const gestureChange = (event: Event) => {
      event.preventDefault();
      if (gesture === undefined || pointers.size) return;
      const pinch = event as GestureEvent;
      controller.zoomTo(gesture * pinch.scale, point(pinch));
    };
    const gestureEnd = (event: Event) => {
      event.preventDefault();
      gesture = undefined;
    };

    const wheel = (event: WheelEvent) => {
      event.preventDefault();
      const unit =
        event.deltaMode === WheelEvent.DOM_DELTA_LINE
          ? LINE
          : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
            ? controller.viewport.height
            : 1;
      if (event.ctrlKey || event.metaKey || notched(event)) {
        // WebKit may report a pinch as both a gesture and a Ctrl+wheel.
        if (gesture === undefined)
          controller.zoomBy(Math.exp(-event.deltaY * unit * 0.01), point(event));
      } else controller.panBy(-event.deltaX * unit, -event.deltaY * unit);
    };

    const pointerDown = (event: PointerEvent) => {
      if (event.pointerType === 'mouse' && event.button !== 0) return;
      element.setPointerCapture(event.pointerId);
      pointers.set(event.pointerId, point(event));
      element.dataset.dragging = '';
    };
    const pointerMove = (event: PointerEvent) => {
      const previous = pointers.get(event.pointerId);
      if (!previous) return;
      const next = point(event);
      if (pointers.size === 1) controller.panBy(next.x - previous.x, next.y - previous.y);
      else {
        const [a, b] = [...pointers.entries()]
          .slice(0, 2)
          .map(([id, at]) =>
            id === event.pointerId ? { from: at, to: next } : { from: at, to: at },
          );
        if (a && b) {
          const middle = (p: Point, q: Point) => ({ x: (p.x + q.x) / 2, y: (p.y + q.y) / 2 });
          const before = middle(a.from, b.from);
          const after = middle(a.to, b.to);
          const distance = Math.hypot(a.from.x - b.from.x, a.from.y - b.from.y);
          if (distance > 0) {
            controller.zoomBy(Math.hypot(a.to.x - b.to.x, a.to.y - b.to.y) / distance, before);
            controller.panBy(after.x - before.x, after.y - before.y);
          }
        }
      }
      pointers.set(event.pointerId, next);
    };
    const pointerEnd = (event: PointerEvent) => {
      pointers.delete(event.pointerId);
      if (!pointers.size) delete element.dataset.dragging;
    };
    const doubleClick = (event: MouseEvent) => controller.step(point(event));

    // Plain keys only: shortcuts with modifiers, such as UI zoom, keep working.
    const dialog = element.closest('dialog');
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey || imeKey(event))
        return;
      const pan =
        (event.shiftKey ? 0.5 : 0.1) *
        Math.min(controller.viewport.width, controller.viewport.height);
      switch (event.key) {
        case '+':
        case '=':
          controller.zoomBy(STEP);
          break;
        case '-':
        case '_':
          controller.zoomBy(1 / STEP);
          break;
        case '0':
          controller.fit();
          break;
        case '1':
          controller.zoomTo(1);
          break;
        case 'ArrowLeft':
        case 'ArrowRight':
          // With nothing to pan to, these keys are left to step through a series.
          if (steps.current && !controller.overflows('width')) return;
          controller.panBy(event.key === 'ArrowLeft' ? pan : -pan, 0);
          break;
        case 'ArrowUp':
          controller.panBy(0, pan);
          break;
        case 'ArrowDown':
          controller.panBy(0, -pan);
          break;
        default:
          return;
      }
      event.preventDefault();
    };

    element.addEventListener('wheel', wheel, { passive: false });
    element.addEventListener('gesturestart', gestureStart);
    element.addEventListener('gesturechange', gestureChange);
    element.addEventListener('gestureend', gestureEnd);
    element.addEventListener('pointerdown', pointerDown);
    element.addEventListener('pointermove', pointerMove);
    element.addEventListener('pointerup', pointerEnd);
    element.addEventListener('pointercancel', pointerEnd);
    element.addEventListener('dblclick', doubleClick);
    dialog?.addEventListener('keydown', key);
    return () => {
      observer.disconnect();
      controller.dispose();
      zoom.current = null;
      element.removeEventListener('wheel', wheel);
      element.removeEventListener('gesturestart', gestureStart);
      element.removeEventListener('gesturechange', gestureChange);
      element.removeEventListener('gestureend', gestureEnd);
      element.removeEventListener('pointerdown', pointerDown);
      element.removeEventListener('pointermove', pointerMove);
      element.removeEventListener('pointerup', pointerEnd);
      element.removeEventListener('pointercancel', pointerEnd);
      element.removeEventListener('dblclick', doubleClick);
      dialog?.removeEventListener('keydown', key);
    };
  }, []);

  const width = size?.width;
  const height = size?.height;
  useEffect(() => {
    sized.current = width && height ? { width, height } : undefined;
    if (sized.current) zoom.current?.load(sized.current);
  }, [width, height]);
  useLayoutEffect(() => {
    // Nothing to do when the lightbox opens: the image is shown once its viewport is measured.
    zoom.current?.show(image.current!, sized.current);
  }, [imageKey]);

  return (
    <Lightbox
      className={`zoom-lightbox ${className}`}
      label={label}
      closeLabel={closeLabel}
      anchor={anchor}
      close={close}
      copy={copy}
      step={step}
      actions={
        <>
          {actions}
          <div className="zoom-controls" role="group" aria-label="Zoom">
            <button
              type="button"
              aria-label="Zoom out"
              title="Zoom out (−)"
              onClick={() => {
                zoom.current?.zoomBy(1 / STEP);
              }}
            >
              −
            </button>
            <button
              type="button"
              className="zoom-percent"
              aria-label="Actual size"
              title="Actual size (1)"
              onClick={() => {
                zoom.current?.zoomTo(1);
              }}
            >
              {percent === undefined ? '–' : `${percent}%`}
            </button>
            <button
              type="button"
              aria-label="Zoom in"
              title="Zoom in (+)"
              onClick={() => {
                zoom.current?.zoomBy(STEP);
              }}
            >
              +
            </button>
            <button
              type="button"
              aria-pressed={fitted}
              title="Fit to pane (0)"
              onClick={() => {
                zoom.current?.fit();
              }}
            >
              Fit
            </button>
          </div>
        </>
      }
    >
      <div ref={viewport} className="zoom-viewer" role="img" aria-label={alt} tabIndex={0}>
        <img
          key={imageKey}
          ref={image}
          src={src}
          alt=""
          draggable={false}
          onLoad={(event) => zoom.current?.load(sized.current ?? loadedSize(event.currentTarget))}
        />
      </div>
    </Lightbox>
  );
}
