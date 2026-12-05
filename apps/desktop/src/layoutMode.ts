import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type RefObject,
} from 'react';
import { useEscapeBeneath } from './hooks';

/** Below this window width the workspace pane is a sheet over the conversation. */
export const WORKSPACE_SHEET_BELOW = 1100;
/** Below this window width the thread list is a sheet too, and the window is one column. */
export const THREAD_SHEET_BELOW = 720;
/** The conversation's least width beside the thread list while the workspace pane is a sheet. */
export const CONVERSATION_MIN = 480;

/**
 * `wide` has three columns. `medium` has the thread list and the
 * conversation, with the workspace pane as a sheet. `narrow` has the
 * conversation alone, with both as sheets.
 */
export type LayoutMode = 'wide' | 'medium' | 'narrow';

export function layoutMode(width: number): LayoutMode {
  if (width < THREAD_SHEET_BELOW) return 'narrow';
  return width < WORKSPACE_SHEET_BELOW ? 'medium' : 'wide';
}

function watchWindow(changed: () => void) {
  window.addEventListener('resize', changed);
  return () => window.removeEventListener('resize', changed);
}

/** The window's layout. A resize renders the caller only when it crosses a threshold. */
export function useLayoutMode(): LayoutMode {
  return useSyncExternalStore(watchWindow, () => layoutMode(window.innerWidth));
}

export type Sheet = 'threads' | 'workspace';

interface OpenSheet {
  kind: Sheet;
  mode: LayoutMode;
  thread: string;
}

const paneOf = (app: HTMLElement | null, kind: Sheet) =>
  app?.querySelector<HTMLElement>(
    kind === 'threads' ? ':scope > .sidebar' : ':scope > .document-pane',
  ) ?? null;

const FOCUSABLE =
  'button:not([disabled]), [href], input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

/**
 * The sheet open over the conversation, if any. It is never stored: growing
 * the window back shows the columns as the user left them.
 *
 * A sheet belongs to the thread and the layout it opened in. Choosing another
 * thread or a destination, or resizing into another layout, closes it. Escape
 * closes it unless a dialog or menu is open over it.
 *
 * `app` is the window's root, whose children are the two panes.
 */
export function useSheets(
  mode: LayoutMode,
  thread: string,
  destination: boolean,
  app: RefObject<HTMLElement | null>,
) {
  const [sheet, setSheet] = useState<OpenSheet>();
  const workspaceHere = (candidate: OpenSheet) =>
    candidate.kind === 'workspace' && candidate.thread === thread && !destination;
  // A workspace sheet opened for the thread being navigated to survives the move.
  const place = `${mode}:${thread}:${destination}`;
  const [shownPlace, setShownPlace] = useState(place);
  if (shownPlace !== place) {
    setShownPlace(place);
    if (sheet && !(sheet.mode === mode && workspaceHere(sheet))) setSheet(undefined);
  }
  const open =
    sheet?.mode === mode && sheet.thread === thread && (sheet.kind === 'threads' || !destination)
      ? sheet.kind
      : undefined;

  const opened = useRef<{ from: HTMLElement | null; keyboard: boolean }>({
    from: null,
    keyboard: false,
  });
  /** Opens `kind` for `target`; `keyboard` moves focus into it. */
  const show = useCallback(
    (kind: Sheet, target: string, keyboard: boolean) => {
      const active = document.activeElement;
      // Opening it again from inside keeps the control that first opened it.
      if (!paneOf(app.current, kind)?.contains(active))
        opened.current = { from: active instanceof HTMLElement ? active : null, keyboard };
      setSheet({ kind, mode, thread: target });
    },
    [app, mode],
  );
  /** Closes the open sheet, or only `kind` when it is given. */
  const close = useCallback(
    (kind?: Sheet) =>
      setSheet((current) => (!kind || current?.kind === kind ? undefined : current)),
    [],
  );
  const dismiss = useCallback(() => close(), [close]);
  useEscapeBeneath(!!open, dismiss);
  useEffect(() => {
    if (!open) return;
    const pane = paneOf(app.current, open);
    if (opened.current.keyboard) pane?.querySelector<HTMLElement>(FOCUSABLE)?.focus();
    return () => {
      // Focus goes back to the opener unless the user has put it somewhere else.
      const active = document.activeElement;
      const left = !active || active === document.body || !!pane?.contains(active);
      if (left && opened.current.from?.isConnected) opened.current.from.focus();
    };
  }, [open, app]);

  return { open, show, close };
}
