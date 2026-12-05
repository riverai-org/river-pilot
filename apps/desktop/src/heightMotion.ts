import { type MouseEvent, type RefObject, useLayoutEffect } from 'react';

export const HEIGHT_MS = 180;

/** Animates `element` from `from` px to its current height; clips it while it moves. */
export function animateHeight(
  element: HTMLElement,
  from: number,
  to = element.offsetHeight,
  fill: FillMode = 'none',
) {
  if (Math.abs(from - to) < 1 || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  const animation = element.animate([{ height: `${from}px` }, { height: `${to}px` }], {
    duration: HEIGHT_MS,
    easing: 'ease-out',
    fill,
  });
  element.dataset.resizing = '';
  const done = () => {
    if (
      !element.getAnimations().some((other) => other !== animation && other.playState === 'running')
    )
      delete element.dataset.resizing;
  };
  animation.onfinish = done;
  animation.oncancel = done;
  return animation;
}

/** Opening a `<details>` row animates its height from its summary's. */
export function useOpenMotion(element: RefObject<HTMLDetailsElement | null>, open: boolean) {
  useLayoutEffect(() => {
    const details = element.current;
    if (!open || !details) return;
    const animation = animateHeight(details, closedHeight(details));
    return () => animation?.cancel();
  }, [element, open]);
}

/** A summary click handler that animates its open `<details>` closed before closing it. */
export function closeWithMotion(event: MouseEvent<HTMLElement>) {
  const details = event.currentTarget.parentElement;
  if (!(details instanceof HTMLDetailsElement) || !details.open) return;
  const animation = animateHeight(details, details.offsetHeight, closedHeight(details), 'forwards');
  if (!animation) return;
  event.preventDefault();
  animation.onfinish = () => {
    details.open = false;
    animation.cancel();
  };
}

function closedHeight(details: HTMLDetailsElement) {
  const summary = details.querySelector<HTMLElement>(':scope > summary');
  const style = getComputedStyle(details);
  return (
    (summary?.offsetHeight ?? 0) + parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
  );
}
