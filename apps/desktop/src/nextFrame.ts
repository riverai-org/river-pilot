/**
 * Runs `flush` once on the next animation frame however many times it is
 * requested before then, so a burst of backend events renders once. A
 * hidden window pauses frames; `fallbackMs` later it runs anyway.
 */
export function coalesceToFrame(flush: () => void, fallbackMs = 250) {
  let frame: number | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const cancel = () => {
    if (frame !== undefined) cancelAnimationFrame(frame);
    clearTimeout(timer);
    frame = undefined;
    timer = undefined;
  };
  const run = () => {
    cancel();
    flush();
  };
  return {
    request() {
      if (timer !== undefined) return;
      frame = typeof requestAnimationFrame === 'function' ? requestAnimationFrame(run) : undefined;
      timer = setTimeout(run, fallbackMs);
    },
    cancel,
  };
}
