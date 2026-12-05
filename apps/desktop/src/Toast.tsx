import { useLayoutEffect, useRef, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';
import { placeAbove } from './placement';

const listeners = new Set<() => void>();
let message: { text: string; anchor: HTMLElement } | undefined;
let timer: ReturnType<typeof setTimeout>;
/** How many toasts have been shown: each one's id. */
let shown = 0;
let last: { text: string; anchor: HTMLElement } | undefined;

export function Toast() {
  const current = useSyncExternalStore(subscribe, () => message);
  const element = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!current || !element.current) return;
    const toast = element.current;
    const position = () => {
      toast.hidden = !current.anchor.isConnected;
      if (!toast.hidden) placeAbove(toast, current.anchor.getBoundingClientRect());
    };
    position();
    window.addEventListener('resize', position);
    window.addEventListener('scroll', position, true);
    return () => {
      window.removeEventListener('resize', position);
      window.removeEventListener('scroll', position, true);
    };
  }, [current]);
  return current
    ? createPortal(
        <div className="toast" role="status" ref={element}>
          {current.text}
        </div>,
        // A modal dialog covers the body, so a toast for something in one shows inside it.
        current.anchor.closest('dialog[open]') ?? document.body,
      )
    : null;
}

/** Shows `text` above `anchor` for a moment; returns its id (`keepToast`), 0 when it shows nothing. */
export function showToast(text: string, anchor: HTMLElement | null): number {
  if (!anchor?.isConnected) return 0;
  shown += 1;
  last = { text, anchor };
  display(last);
  return shown;
}

/**
 * Shows the toast `id` again for another moment, only while no other toast
 * has been shown since: a newer line is never replaced. False once one has.
 */
export function keepToast(id: number): boolean {
  if (id === 0 || id !== shown || !last?.anchor.isConnected) return false;
  display(last);
  return true;
}

function display(toast: { text: string; anchor: HTMLElement }) {
  clearTimeout(timer);
  message = toast;
  listeners.forEach((notify) => notify());
  timer = setTimeout(() => {
    message = undefined;
    listeners.forEach((notify) => notify());
  }, 1800);
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  return () => {
    listeners.delete(notify);
  };
}
