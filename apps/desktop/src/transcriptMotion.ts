import { HEIGHT_MS } from './heightMotion';

/** How long the jump to the latest message glides. */
const JUMP_MS = 420;

export function transcriptMotion(
  viewport: HTMLElement,
  floor: HTMLElement,
  content: HTMLElement,
  initialScroll: number,
  changed: (position: number, following: boolean) => void,
  initialFollowing = initialScroll === 0,
) {
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  const offsets = new WeakMap<Element, number>();
  const heights = new WeakMap<Element, number>();
  const held = new Map<HTMLElement, { width: string; boxSizing: string }>();
  let resizing = false;
  let overflowX = '';
  let following = initialFollowing;
  let position = initialScroll;
  let extent = 0;
  let height = viewport.clientHeight;
  let width = viewport.clientWidth;
  let contentWidth = content.clientWidth;
  let first = true;
  let reset = false;
  // Set by the jump to the latest message, which glides there instead of cutting.
  let jumping = false;
  let preserveAnchor = false;
  // Set by a reflow that holds the reader's place, the only thing that pads the floor past
  // the content. A scroll releases it once no padding remains.
  let holding = false;
  let padded = false;
  let frame = 0;
  let deadline = 0;
  let reflowTimer = 0;
  let target = 0;
  let anchorRemainder = 0;

  function restoreRow(row: HTMLElement) {
    const style = held.get(row);
    if (!style) return;
    Object.assign(row.style, style);
    held.delete(row);
  }

  function resizeRows() {
    if (!resizing) return;
    const bounds = viewport.getBoundingClientRect();
    const rows = Array.from(content.children, (child) => {
      const row = child as HTMLElement;
      const rect = row.getBoundingClientRect();
      return {
        row,
        width: rect.width,
        visible: rect.bottom >= bounds.top && rect.top <= bounds.bottom,
      };
    });
    for (const { row, width, visible } of rows) {
      if (visible) restoreRow(row);
      else if (!held.has(row)) {
        const { width: originalWidth, boxSizing } = row.style;
        held.set(row, { width: originalWidth, boxSizing });
        row.style.boxSizing = 'border-box';
        row.style.width = `${width}px`;
      }
    }
  }

  function resizeChanged() {
    const active = document.body.classList.contains('resizing');
    if (active === resizing) return;
    resizing = active;
    cancel();
    if (resizing) {
      overflowX = viewport.style.overflowX;
      viewport.style.overflowX = 'hidden';
      resizeRows();
    } else {
      viewport.style.overflowX = overflowX;
      const bounds = viewport.getBoundingClientRect();
      const anchor = Array.from(content.children).find(
        (row) => row.getBoundingClientRect().bottom > bounds.top,
      );
      const top = anchor?.getBoundingClientRect().top;
      for (const row of held.keys()) restoreRow(row);
      if (!following && anchor && top !== undefined)
        write(position + anchor.getBoundingClientRect().top - top);
      reset = true;
      update();
    }
  }

  function cancel() {
    cancelAnimationFrame(frame);
    clearTimeout(deadline);
    frame = 0;
    deadline = 0;
  }

  function scrollPosition() {
    return Math.max(0, Math.min(viewport.scrollTop, viewport.scrollHeight - viewport.clientHeight));
  }

  function write(top: number) {
    viewport.scrollTop = top;
    position = scrollPosition();
    if (!following && position < top - 1) following = atBottom();
    changed(position, following);
  }

  function scrolled() {
    const top = scrollPosition();
    if (Math.abs(top - position) < 1) return false;
    cancel();
    position = top;
    anchorRemainder = 0;
    if (!padded) holding = false;
    following = atBottom();
    changed(position, following);
    return true;
  }

  function atBottom() {
    return !padded && viewport.scrollHeight - viewport.clientHeight - position < 2;
  }

  function move(top: number, animate: boolean, duration = HEIGHT_MS) {
    if (top === target && (frame || Math.abs(top - position) < 1)) return;
    cancel();
    target = top;
    if (!animate || reduced.matches || top <= position) {
      write(top);
      return;
    }
    const from = position;
    const started = performance.now();
    const tick = (now: number) => {
      frame = 0;
      if (
        height !== viewport.clientHeight ||
        width !== viewport.clientWidth ||
        contentWidth !== content.clientWidth
      ) {
        update();
        return;
      }
      if (scrolled()) return;
      const elapsed = Math.min(1, (now - started) / duration);
      write(from + (target - from) * (1 - (1 - elapsed) ** 3));
      if (elapsed < 1) frame = requestAnimationFrame(tick);
      else cancel();
    };
    frame = requestAnimationFrame(tick);
    deadline = window.setTimeout(() => {
      cancel();
      if (
        height !== viewport.clientHeight ||
        width !== viewport.clientWidth ||
        contentWidth !== content.clientWidth
      ) {
        update();
        return;
      }
      if (!scrolled()) write(target);
    }, duration + 20);
  }

  function update() {
    const resized =
      height !== viewport.clientHeight ||
      width !== viewport.clientWidth ||
      contentWidth !== content.clientWidth;
    if (!first && !reset) {
      const expected = resized
        ? Math.min(position, viewport.scrollHeight - viewport.clientHeight)
        : position;
      if (Math.abs(viewport.scrollTop - expected) >= 1) scrolled();
    }
    let shift = 0;
    let anchorShift: number | undefined;
    const bounds = viewport.getBoundingClientRect();
    const contentBounds = content.getBoundingClientRect();
    for (const child of content.children) {
      const rect = child.getBoundingClientRect();
      // Native page zoom rounds scrollTop separately from rendered coordinates.
      // Measure within the content so scrolling cannot look like a row reflow.
      const measured = rect.top - contentBounds.top;
      const previous = offsets.get(child);
      // Keep the last accepted offset through rectangle rounding noise. Real
      // subpixel changes accumulate until they exceed this layout-unit tolerance.
      const top =
        previous !== undefined && Math.abs(measured - previous) < 1 / 64 ? previous : measured;
      const previousHeight = heights.get(child);
      if (
        anchorShift === undefined &&
        previous !== undefined &&
        previousHeight !== undefined &&
        previous + previousHeight > bounds.top - contentBounds.top &&
        previous < bounds.bottom - contentBounds.top
      )
        anchorShift = top - previous;
      heights.set(child, rect.height);
      if (previous !== undefined && !child.classList.contains('status-slot')) {
        shift = Math.max(shift, top - previous);
      }
      offsets.set(child, top);
    }
    if (first || resized || reset || following) anchorRemainder = 0;
    if (first || resized || reset || !following) shift = 0;
    const readingShift = !first && !resized && !reset && !following ? (anchorShift ?? 0) : 0;
    const reflowing =
      reset || width !== viewport.clientWidth || contentWidth !== content.clientWidth;
    const hold = preserveAnchor || (holding && !reflowing);
    const style = getComputedStyle(viewport);
    if (first || width !== viewport.clientWidth) {
      const innerWidth = Math.max(
        0,
        viewport.clientWidth -
          (parseFloat(style.paddingLeft) || 0) -
          (parseFloat(style.paddingRight) || 0),
      );
      if (innerWidth > 0) viewport.style.setProperty?.('--transcript-width', `${innerWidth}px`);
    }
    const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
    const contentHeight = contentBounds.height;
    extent = Math.max(
      contentHeight,
      first || following || !hold
        ? 0
        : Math.min(
            position + readingShift + shift + viewport.clientHeight - padding,
            contentHeight +
              viewport.clientHeight -
              padding -
              Math.min(contentHeight, viewport.clientHeight) / 2,
          ),
    );
    floor.style.minHeight = `${Math.ceil(extent)}px`;
    const natural = Array.from(floor.children).reduce(
      (sum, child) => sum + child.getBoundingClientRect().height,
      0,
    );
    padded = Math.ceil(extent) > Math.ceil(natural);
    if (first) {
      viewport.scrollTop = initialScroll;
      position = scrollPosition();
      following = initialFollowing || atBottom();
      changed(position, following);
    } else if (resized && !reflowing && viewport.scrollTop < position) {
      write(position);
    }
    if (shift > 0 || readingShift !== 0) {
      cancel();
      const next = position + shift + readingShift + anchorRemainder;
      write(next);
      anchorRemainder = next - position;
    }
    if (following) {
      const bottom = viewport.scrollHeight - viewport.clientHeight;
      if (jumping) move(bottom, !first && !resized, JUMP_MS);
      else move(bottom, !first && !resized && !reset);
    } else if (resized || reset || Math.abs(scrollPosition() - position) >= 1) {
      position = scrollPosition();
      following = atBottom();
      changed(position, following);
    }
    first = false;
    reset = false;
    jumping = false;
    preserveAnchor = false;
    height = viewport.clientHeight;
    width = viewport.clientWidth;
    contentWidth = content.clientWidth;
    resizeRows();
  }

  function preferencesChanged() {
    if (!reduced.matches) return;
    cancel();
    if (following) write(target);
    for (const child of content.children) {
      for (const animation of child.getAnimations()) animation.cancel();
    }
  }

  const resizeObserver = new MutationObserver(resizeChanged);
  resizeObserver.observe(document.body, { attributes: true, attributeFilter: ['class'] });
  viewport.addEventListener('scroll', resizeRows);
  const observer = new ResizeObserver(update);
  observer.observe(content);
  observer.observe(viewport);
  reduced.addEventListener('change', preferencesChanged);
  update();
  resizeChanged();

  return {
    update,
    following: () => following,
    scrolled() {
      if (
        height !== viewport.clientHeight ||
        width !== viewport.clientWidth ||
        contentWidth !== content.clientWidth
      )
        update();
      else scrolled();
    },
    reflow(holdPosition: boolean | 'preserve' = false) {
      cancel();
      if (holdPosition === true) following = false;
      preserveAnchor = holdPosition === 'preserve' ? holding : holdPosition;
      if (holdPosition !== 'preserve') holding = holdPosition;
      reset = true;
      clearTimeout(reflowTimer);
      reflowTimer = window.setTimeout(update, 0);
    },
    /** Goes to the newest message: at once, or gliding there when the user asked to by the button. */
    latest(glide = false) {
      cancel();
      following = true;
      reset = true;
      jumping = glide;
      update();
    },
    dispose() {
      cancel();
      clearTimeout(reflowTimer);
      observer.disconnect();
      resizeObserver.disconnect();
      viewport.removeEventListener('scroll', resizeRows);
      if (resizing) viewport.style.overflowX = overflowX;
      for (const row of held.keys()) restoreRow(row);
      reduced.removeEventListener('change', preferencesChanged);
    },
  };
}
