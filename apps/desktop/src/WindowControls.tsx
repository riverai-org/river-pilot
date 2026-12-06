import { memo, useEffect, useState } from 'react';
import { createPortal } from 'react-dom';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { watchWindow } from './windowWatch';

function findTopOpenDialog(): HTMLDialogElement | null {
  if (typeof document === 'undefined') return null;
  const open = document.querySelectorAll<HTMLDialogElement>('dialog[open]');
  return open.length > 0 ? open[open.length - 1] : null;
}

/**
 * Tracks the topmost open `<dialog[open]>` in the document so `WindowControls`
 * can portal into its top-layer subtree (which remains non-inert while
 * `showModal()` makes the rest of the document inert).
 */
function useTopModalDialog(): HTMLDialogElement | null {
  const [modal, setModal] = useState<HTMLDialogElement | null>(() => findTopOpenDialog());

  useEffect(() => {
    if (typeof document === 'undefined' || !document.body) return;
    // Track open order so out-of-DOM-order nested `showModal()` dialogs still pick the latest.
    const stack: HTMLDialogElement[] = [
      ...document.querySelectorAll<HTMLDialogElement>('dialog[open]'),
    ];
    const sync = () => {
      for (let i = stack.length - 1; i >= 0; i--) {
        const dialog = stack[i];
        if (!dialog.isConnected || !dialog.hasAttribute('open')) {
          stack.splice(i, 1);
        }
      }
      for (const dialog of document.querySelectorAll<HTMLDialogElement>('dialog[open]')) {
        if (!stack.includes(dialog)) {
          stack.push(dialog);
        }
      }
      const next = stack.length > 0 ? stack[stack.length - 1] : null;
      setModal((current) => (current === next ? current : next));
    };
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(document.body, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ['open'],
    });
    return () => observer.disconnect();
  }, []);

  return modal;
}

/**
 * Tracks whether the main window is maximized (used on Linux and Windows to swap
 * the Maximize/Restore glyph, hide resize handles, and drop the outer 1px frame).
 */
export function useWindowMaximized(enabled: boolean, fail: (error: unknown) => void): boolean {
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!enabled) return;
    const win = getCurrentWindow();
    return watchWindow(
      [(update) => win.onResized(update)],
      () => win.isMaximized(),
      setMaximized,
      fail,
    );
  }, [enabled, fail]);

  useEffect(() => {
    const root = document.documentElement;
    if (enabled && maximized) {
      root.dataset.maximized = 'true';
    } else {
      delete root.dataset.maximized;
    }
    return () => {
      delete root.dataset.maximized;
    };
  }, [enabled, maximized]);

  return enabled && maximized;
}

/** Minimize, Maximize/Restore, and Close buttons for the frameless Linux/Windows header bar. */
export const WindowControls = memo(function WindowControls({
  maximized,
  fail,
}: {
  maximized: boolean;
  fail(error: unknown): void;
}) {
  const modal = useTopModalDialog();
  const buttons = (
    <div
      className={modal ? 'window-controls window-controls-modal' : 'window-controls'}
      data-tauri-drag-region="false"
      onClick={modal ? (event) => event.stopPropagation() : undefined}
    >
      <button
        type="button"
        className="window-control"
        aria-label="Minimize"
        title="Minimize"
        onClick={() => {
          void getCurrentWindow().minimize().catch(fail);
        }}
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="M3.5 8.5h9"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.25"
            strokeLinecap="round"
          />
        </svg>
      </button>
      <button
        type="button"
        className="window-control"
        aria-label={maximized ? 'Restore' : 'Maximize'}
        title={maximized ? 'Restore' : 'Maximize'}
        onClick={() => {
          void getCurrentWindow().toggleMaximize().catch(fail);
        }}
      >
        {maximized ? (
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <path
              d="M5.5 5.5V4a.5.5 0 0 1 .5-.5h6a.5.5 0 0 1 .5.5v6a.5.5 0 0 1-.5.5h-1.5"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.2"
              strokeLinejoin="round"
            />
            <rect
              x="3.5"
              y="5.5"
              width="7"
              height="7"
              rx="0.75"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.2"
            />
          </svg>
        ) : (
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <rect
              x="3.5"
              y="3.5"
              width="9"
              height="9"
              rx="0.75"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.2"
            />
          </svg>
        )}
      </button>
      <button
        type="button"
        className="window-control close"
        aria-label="Close"
        title="Close"
        onClick={() => {
          void getCurrentWindow().close().catch(fail);
        }}
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="M4.25 4.25 11.75 11.75M11.75 4.25 4.25 11.75"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.25"
            strokeLinecap="round"
          />
        </svg>
      </button>
    </div>
  );

  if (modal) {
    return (
      <>
        <div className="window-controls-spacer" aria-hidden="true" />
        {createPortal(buttons, modal)}
      </>
    );
  }
  return buttons;
});
