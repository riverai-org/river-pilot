import {
  Activity,
  Component,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { applyPalette, currentPalette, PALETTE_CHOSEN_EVENT, palettes } from './colorTheme';
import type {
  ThemeSidebarDividerProps,
  ThemeSidebarExtension,
  ThemeSidebarViewProps,
} from './extensions';
import type { AttachState } from './HostChip';
import { hostsSnapshot, subscribeHostDirectory } from './hosts';
import { claimEscape } from './hooks';
import { hasOpenDialog, imeKey } from './keys';
import { linkReturns } from './linkEpoch';
import { RenderFailure } from './RenderFailure';
import { report } from './report';
import type { Warp } from './types';

const PALETTE_KEY = 'river-pilot-palette';
const inactive = () => () => {};
const unavailable = () => false;

/**
 * The alternate sidebar view belonging to the user's *chosen* theme (never
 * hover previews in the theme picker).
 */
export function chosenThemeSidebar(): ThemeSidebarExtension | undefined {
  try {
    const chosen = currentPalette();
    return palettes.find((palette) => palette.id === chosen)?.sidebarView;
  } catch {
    return undefined;
  }
}

/** Subscribes to changes in the chosen theme's sidebar view (same-window and cross-window). */
export function subscribeChosenThemeSidebar(listener: (revoked: boolean) => void) {
  let last = chosenThemeSidebar();
  const notify = (forceRevoked = false) => {
    const next = chosenThemeSidebar();
    const revoked = forceRevoked || (Boolean(last) && next !== last);
    if (next === last && !revoked) return;
    last = next;
    listener(revoked);
  };
  const onChosen = () => notify();
  const onStorage = (event: StorageEvent) => {
    if (event.key !== PALETTE_KEY && event.key !== null) return;
    try {
      if (event.storageArea && event.storageArea !== localStorage) return;
    } catch {
      notify(true);
      return;
    }
    // Keep the document palette in sync across windows even when Settings is closed.
    try {
      applyPalette(currentPalette());
    } catch {
      // Ignore storage read errors; notify below still fails closed.
    }
    notify(event.key === null ? event.storageArea !== null : event.newValue !== last?.id);
  };
  window.addEventListener(PALETTE_CHOSEN_EVENT, onChosen);
  window.addEventListener('storage', onStorage);
  return () => {
    window.removeEventListener(PALETTE_CHOSEN_EVENT, onChosen);
    window.removeEventListener('storage', onStorage);
  };
}

export function useChosenThemeSidebar(): ThemeSidebarExtension | undefined {
  return useSyncExternalStore(
    useCallback((notify: () => void) => subscribeChosenThemeSidebar(() => notify()), []),
    chosenThemeSidebar,
  );
}

export function themeSidebarAttached(attach: AttachState, host: string) {
  return (
    !!host &&
    attach.state === 'connected' &&
    attach.daemon?.host === host &&
    !attach.daemon.shared &&
    !attach.clientOnly &&
    !attach.syncing &&
    !attach.gapSince &&
    !attach.quietSince &&
    attach.data !== 'down'
  );
}

type Route = {
  extensionId: string;
  host: string;
  session: number;
  highlight?: string;
  room?: string;
};

type PageState = {
  route?: Route;
  dismissedFor?: string;
  generation: number;
};

/**
 * Manages the lifecycle of a theme-contributed alternate sidebar view:
 * - Only activates when a theme with `sidebarView` is *chosen* (never on hover preview).
 * - Automatically opens the view when the theme is chosen and the local host is attached.
 * - Advances a visit generation on every revocation so same-batch revocation+recovery
 *   remounts the panel cleanly, re-fetches authoritative share state, and closes stale menus.
 * - Lets the user toggle back to the regular thread list without switching themes,
 *   and clears dismissal when switching away to another theme (even within one batch).
 */
export function useThemeSidebarWindow(
  ready: boolean,
  host: string,
  attach: AttachState,
  session: number,
  visible: boolean,
  warps: Warp[],
) {
  const extension = useChosenThemeSidebar();
  const enabled = Boolean(extension) && ready;
  const [page, setPage] = useState<PageState>({ generation: 0 });
  const mounted = useRef<{ page: PageState; visible: boolean; extensionId: string }>(undefined);
  const reset = useCallback((clearDismissal = false) => {
    mounted.current = undefined;
    setPage((prev) => {
      const nextDismissed = clearDismissal ? undefined : prev.dismissedFor;
      return {
        generation: prev.generation + 1,
        dismissedFor: nextDismissed,
      };
    });
  }, []);
  const ownsHost = useCallback(() => {
    const { self } = hostsSnapshot();
    return self.id === host && !self.shared;
  }, [host]);
  const watchHost = useCallback(
    (notify: () => void) =>
      subscribeHostDirectory(() => {
        if (!ownsHost()) reset(false);
        notify();
      }),
    [ownsHost, reset],
  );
  const local = useSyncExternalStore(
    enabled ? watchHost : inactive,
    enabled ? ownsHost : unavailable,
  );
  const available = Boolean(extension) && local && themeSidebarAttached(attach, host);
  const extensionId = extension?.id;
  const { route, dismissedFor, generation } = page;
  const dismissed = Boolean(extensionId && dismissedFor === extensionId);
  const matchingRoute =
    available &&
    extensionId &&
    !dismissed &&
    route?.extensionId === extensionId &&
    route.host === host &&
    route.session === session
      ? route
      : undefined;
  const defaultRoute = useMemo<Route | undefined>(
    () => (available && extensionId && !dismissed ? { extensionId, host, session } : undefined),
    [available, extensionId, dismissed, host, session],
  );
  const activeRoute = matchingRoute ?? defaultRoute;
  const visitKey = activeRoute
    ? `${activeRoute.extensionId}:${activeRoute.host}:${activeRoute.session}:${generation}`
    : undefined;
  const room = activeRoute?.room
    ? warps.find((w) => w.id === activeRoute.room && !w.sharedHost)
    : undefined;

  // Clear stale route when unavailable or switched to another theme/host/session.
  if (route && !matchingRoute) {
    setPage((prev) => ({
      generation: prev.generation + 1,
      dismissedFor: prev.dismissedFor === extensionId ? prev.dismissedFor : undefined,
    }));
  } else if (dismissedFor && dismissedFor !== extensionId) {
    setPage((prev) => ({ generation: prev.generation + 1 }));
  } else if (matchingRoute?.room && !room) {
    setPage((prev) => ({
      generation: prev.generation,
      route: { ...matchingRoute, room: undefined, highlight: undefined },
    }));
  }

  const connection = available ? linkReturns() : undefined;
  const visit = useMemo(
    () =>
      available && extensionId
        ? { extensionId, host, session, visible, page, connection }
        : undefined,
    [available, extensionId, host, session, visible, page, connection],
  );

  useLayoutEffect(() => {
    if (!enabled) return;
    return subscribeChosenThemeSidebar((revoked) => {
      if (revoked || chosenThemeSidebar()?.id !== extensionId) reset(true);
    });
  }, [enabled, extensionId, reset]);

  useLayoutEffect(() => {
    if (!visit) return;
    mounted.current = visit;
    return () => {
      mounted.current = undefined;
    };
  }, [visit]);

  const current = useCallback(
    () =>
      !!visit?.visible &&
      mounted.current === visit &&
      chosenThemeSidebar()?.id === visit.extensionId &&
      !document.hidden &&
      ownsHost() &&
      visit.connection === linkReturns(),
    [visit, ownsHost],
  );

  const open = useCallback(() => {
    if (activeRoute || !extensionId || !current()) return;
    setPage((prev) => ({
      generation: prev.generation + 1,
      route: { extensionId, host, session },
    }));
  }, [current, activeRoute, extensionId, host, session]);

  const enter = useCallback(
    (id: string) => {
      if (activeRoute && current()) {
        setPage((prev) => ({
          generation: prev.generation,
          route: { ...activeRoute, highlight: id, room: id },
        }));
      }
    },
    [activeRoute, current],
  );

  const back = useCallback(() => {
    if (activeRoute && current()) {
      setPage((prev) => ({
        generation: prev.generation,
        route: { ...activeRoute, room: undefined },
      }));
    }
  }, [activeRoute, current]);

  const dismiss = useCallback(() => {
    if (!extensionId) return;
    mounted.current = undefined;
    setPage((prev) => ({ generation: prev.generation + 1, dismissedFor: extensionId }));
  }, [extensionId]);

  const close = useCallback(() => {
    if (!activeRoute || !extensionId || !current()) return;
    const list: PageState = { generation: page.generation + 1, dismissedFor: extensionId };
    mounted.current = undefined;
    setPage(list);
    requestAnimationFrame(() => {
      if (
        mounted.current?.page !== list ||
        !mounted.current.visible ||
        chosenThemeSidebar()?.id !== extensionId ||
        document.hidden ||
        hasOpenDialog() ||
        document.activeElement !== document.body
      )
        return;
      document
        .querySelector<HTMLButtonElement>('.sidebar-view-entry')
        ?.focus({ preventScroll: true });
    });
  }, [activeRoute, extensionId, current, page.generation]);

  return {
    extension: available ? extension : undefined,
    activeRoute,
    visitKey,
    room,
    open: available ? open : undefined,
    current,
    reset,
    dismiss,
    enter,
    back,
    close,
  };
}

// Keep the ordinary list's scroll position but disconnect its effects while hidden.
export function ThreadList({ hidden, children }: { hidden: boolean; children: ReactNode }) {
  return (
    <Activity mode={hidden ? 'hidden' : 'visible'}>
      <RenderFailure part="thread list">{children}</RenderFailure>
    </Activity>
  );
}

export function preventSidebarViewRepeat(event: React.KeyboardEvent) {
  if (event.key === 'Enter' && event.repeat) event.preventDefault();
}

/**
 * Error boundary wrapping an optional lazy divider so a failed chunk degrades
 * cleanly to the ordinary splitter without taking down the window.
 */
export class ThemeSidebarDivider extends Component<
  ThemeSidebarDividerProps & { extension: ThemeSidebarExtension }
> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown) {
    void report(error);
  }

  componentDidUpdate(prevProps: ThemeSidebarDividerProps & { extension: ThemeSidebarExtension }) {
    if (prevProps.extension !== this.props.extension && this.state.failed) {
      this.setState({ failed: false });
    }
  }

  render() {
    const { extension, ...props } = this.props;
    const plain = (
      <div
        role="separator"
        aria-label="Resize sidebar"
        className="splitter"
        onPointerDown={props.resize}
      />
    );
    if (this.state.failed || !extension.Divider) return plain;
    const Divider = extension.Divider;
    return (
      <Suspense fallback={plain}>
        <Divider {...props} />
      </Suspense>
    );
  }
}

/**
 * Polite focus helper for the Suspense/error fallback: takes focus only when
 * nothing else owns it (`document.body`) or focus was on `.sidebar-view-entry`,
 * never stealing focus from a composer `<textarea>` or open dialog during auto-open.
 */
function FallbackCloseButton({ label, onClose }: { label: string; onClose: () => void }) {
  const ref = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const button = ref.current;
    if (!button || document.hidden || hasOpenDialog()) return;
    const active = document.activeElement;
    if (active === document.body || active?.closest?.('.sidebar-view-entry')) {
      button.focus({ preventScroll: true });
    }
  }, []);
  return (
    <button ref={ref} type="button" onClick={onClose}>
      {label}
    </button>
  );
}

// A failed lazy import must not strand the user outside the ordinary list.
export class ThemeSidebarBridge extends Component<
  ThemeSidebarViewProps & { extension: ThemeSidebarExtension }
> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown) {
    void report(error);
  }

  componentDidUpdate(prevProps: ThemeSidebarViewProps & { extension: ThemeSidebarExtension }) {
    if (prevProps.extension !== this.props.extension && this.state.failed) {
      this.setState({ failed: false });
    }
  }

  render() {
    const { extension, ...viewProps } = this.props;
    const Panel = extension.Panel;
    const fallback = (
      <div
        className="sidebar-view-unavailable"
        onKeyDown={(event) => {
          preventSidebarViewRepeat(event);
          if (imeKey(event.nativeEvent)) event.stopPropagation();
          else if (claimEscape(event.nativeEvent) && !event.repeat) viewProps.onClose();
        }}
      >
        {!this.state.failed && <p role="status">{extension.openingMessage}</p>}
        <FallbackCloseButton label={extension.closeButtonLabel} onClose={viewProps.onClose} />
      </div>
    );
    if (this.state.failed) return fallback;
    return (
      <Suspense fallback={fallback}>
        <Panel {...viewProps} />
      </Suspense>
    );
  }
}
