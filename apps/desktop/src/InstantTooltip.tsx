import { useEffect, useRef } from 'react';
import { placeAbove } from './placement';

/**
 * The window's one instant tooltip. Hovering or focusing an element with a `data-tooltip`
 * attribute shows that text above it at once, with no delay; the hovered element wins, and the
 * focused one keeps its tooltip until focus leaves or Escape dismisses it. It sits in the top
 * layer, so scrolling regions cannot clip it, and one delegated listener serves every element,
 * so a long transcript adds no per-element state or listeners.
 */
export function InstantTooltip() {
  const tooltip = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const element = tooltip.current!;
    let hovered: Element | undefined;
    let focused: Element | undefined;
    let anchor: Element | undefined;
    const tooltipText = (target: Element | undefined) => target?.getAttribute('data-tooltip') ?? '';
    // `aria-describedby` is an ID list; the tooltip adds and removes only its own ID.
    const describe = (target: Element, described: boolean) => {
      const ids = (target.getAttribute('aria-describedby') ?? '')
        .split(/\s+/)
        .filter((id) => id && id !== element.id);
      if (described) ids.push(element.id);
      if (ids.length) target.setAttribute('aria-describedby', ids.join(' '));
      else target.removeAttribute('aria-describedby');
    };
    const update = () => {
      if (!hovered?.isConnected) hovered = undefined;
      if (!focused?.isConnected) focused = undefined;
      const next = tooltipText(hovered) ? hovered : tooltipText(focused) ? focused : undefined;
      if (anchor && anchor !== next) describe(anchor, false);
      if (!next) {
        if (anchor) {
          anchor = undefined;
          observer.disconnect();
          element.hidePopover();
        }
        return;
      }
      if (!anchor) {
        element.showPopover();
        observer.observe(document.body, {
          subtree: true,
          childList: true,
          attributeFilter: ['data-tooltip'],
        });
      }
      if (anchor !== next) describe(next, true);
      anchor = next;
      const text = tooltipText(next);
      if (element.textContent !== text) element.textContent = text;
      placeAbove(element, next.getBoundingClientRect());
    };
    // While shown, the tooltip follows its element's text and position as the page re-renders,
    // and hides once the element is gone.
    const observer = new MutationObserver(update);
    const target = (event: Event) =>
      event.target instanceof Element
        ? (event.target.closest('[data-tooltip]') ?? undefined)
        : undefined;
    const over = (event: MouseEvent) => {
      if (target(event) === hovered) return;
      hovered = target(event);
      update();
    };
    // Hovering elsewhere in the window lands on `mouseover`; only leaving the window needs `mouseout`.
    const out = (event: MouseEvent) => {
      if (event.relatedTarget || !hovered) return;
      hovered = undefined;
      update();
    };
    const focusIn = (event: FocusEvent) => {
      focused = target(event);
      update();
    };
    const focusOut = (event: FocusEvent) => {
      if (event.target !== focused) return;
      focused = undefined;
      update();
    };
    const dismiss = () => {
      hovered = focused = undefined;
      update();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && anchor) dismiss();
    };
    const follow = () => {
      if (anchor) update();
    };
    document.addEventListener('mouseover', over);
    document.addEventListener('mouseout', out);
    document.addEventListener('focusin', focusIn);
    document.addEventListener('focusout', focusOut);
    window.addEventListener('keydown', escape, true);
    window.addEventListener('scroll', follow, true);
    window.addEventListener('resize', follow);
    window.addEventListener('blur', dismiss);
    return () => {
      dismiss();
      document.removeEventListener('mouseover', over);
      document.removeEventListener('mouseout', out);
      document.removeEventListener('focusin', focusIn);
      document.removeEventListener('focusout', focusOut);
      window.removeEventListener('keydown', escape, true);
      window.removeEventListener('scroll', follow, true);
      window.removeEventListener('resize', follow);
      window.removeEventListener('blur', dismiss);
    };
  }, []);
  return (
    <div
      ref={tooltip}
      id="instant-tooltip"
      className="instant-tooltip"
      role="tooltip"
      popover="manual"
    />
  );
}
