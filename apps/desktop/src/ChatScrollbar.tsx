import { memo, useLayoutEffect, useRef, type RefObject } from 'react';

export const ChatScrollbar = memo(function ChatScrollbar({
  viewport,
  content,
  controls,
}: {
  viewport: RefObject<HTMLDivElement | null>;
  content: RefObject<HTMLDivElement | null>;
  controls: string;
}) {
  const rail = useRef<HTMLDivElement>(null);
  const thumb = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const scroll = viewport.current;
    const track = rail.current;
    const handle = thumb.current;
    const body = content.current;
    if (!scroll || !track || !handle || !body) return;
    let frame = 0;
    let drag: { pointer: number; y: number; top: number } | undefined;
    const geometry = () => {
      const maximum = Math.max(0, scroll.scrollHeight - scroll.clientHeight);
      const height = Math.min(
        track.clientHeight,
        Math.max(20, (track.clientHeight * scroll.clientHeight) / Math.max(1, scroll.scrollHeight)),
      );
      return { maximum, height, travel: track.clientHeight - height };
    };
    const update = () => {
      frame = 0;
      const maximum = Math.max(0, scroll.scrollHeight - scroll.clientHeight);
      track.hidden = maximum === 0;
      const { height, travel } = geometry();
      const top = Math.max(0, Math.min(maximum, scroll.scrollTop));
      handle.style.height = `${height}px`;
      handle.style.transform = `translateY(${maximum ? (top / maximum) * travel : 0}px)`;
      track.setAttribute('aria-valuemax', String(Math.round(maximum)));
      track.setAttribute('aria-valuenow', String(Math.round(top)));
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(update);
    };
    const down = (event: PointerEvent) => {
      if (event.button !== 0) return;
      event.preventDefault();
      track.focus({ preventScroll: true });
      if (event.target === handle) {
        drag = { pointer: event.pointerId, y: event.clientY, top: scroll.scrollTop };
        track.setPointerCapture(event.pointerId);
      } else {
        scroll.scrollTop +=
          (event.clientY < handle.getBoundingClientRect().top ? -1 : 1) * scroll.clientHeight;
        schedule();
      }
    };
    const move = (event: PointerEvent) => {
      if (!drag || drag.pointer !== event.pointerId) return;
      const { maximum, travel } = geometry();
      if (travel > 0)
        scroll.scrollTop = Math.max(
          0,
          Math.min(maximum, drag.top + ((event.clientY - drag.y) * maximum) / travel),
        );
      schedule();
    };
    const up = (event: PointerEvent) => {
      if (drag?.pointer !== event.pointerId) return;
      drag = undefined;
      if (track.hasPointerCapture(event.pointerId)) track.releasePointerCapture(event.pointerId);
    };
    const key = (event: KeyboardEvent) => {
      const { maximum } = geometry();
      let top = scroll.scrollTop;
      switch (event.key) {
        case 'ArrowUp':
          top -= 40;
          break;
        case 'ArrowDown':
          top += 40;
          break;
        case 'PageUp':
          top -= scroll.clientHeight;
          break;
        case 'PageDown':
          top += scroll.clientHeight;
          break;
        case 'Home':
          top = 0;
          break;
        case 'End':
          top = maximum;
          break;
        default:
          return;
      }
      event.preventDefault();
      event.stopPropagation();
      scroll.scrollTop = Math.max(0, Math.min(maximum, top));
      schedule();
    };
    const wheel = (event: WheelEvent) => {
      if (!event.deltaY) return;
      event.preventDefault();
      scroll.scrollTop +=
        event.deltaY *
        (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? scroll.clientHeight : 1);
      schedule();
    };
    const observer = new ResizeObserver(schedule);
    observer.observe(scroll);
    observer.observe(body);
    scroll.addEventListener('scroll', schedule, { passive: true });
    track.addEventListener('pointerdown', down);
    track.addEventListener('pointermove', move);
    track.addEventListener('pointerup', up);
    track.addEventListener('pointercancel', up);
    track.addEventListener('lostpointercapture', up);
    track.addEventListener('keydown', key);
    track.addEventListener('wheel', wheel, { passive: false });
    update();
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame);
      scroll.removeEventListener('scroll', schedule);
      track.removeEventListener('pointerdown', down);
      track.removeEventListener('pointermove', move);
      track.removeEventListener('pointerup', up);
      track.removeEventListener('pointercancel', up);
      track.removeEventListener('lostpointercapture', up);
      track.removeEventListener('keydown', key);
      track.removeEventListener('wheel', wheel);
    };
  }, [viewport, content]);
  return (
    <div
      ref={rail}
      className="chat-scrollbar"
      role="scrollbar"
      aria-label="Chat scroll position"
      aria-controls={controls}
      aria-orientation="vertical"
      aria-valuemin={0}
      aria-valuemax={0}
      aria-valuenow={0}
      tabIndex={0}
    >
      <div ref={thumb} className="chat-scrollbar-thumb" />
    </div>
  );
});
