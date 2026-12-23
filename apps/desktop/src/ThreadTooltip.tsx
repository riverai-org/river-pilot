import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type CSSProperties,
  type ReactNode,
  type RefObject,
} from 'react';
import { grantLines } from './Approval';
import { activeThreadBadges, activeThreadFlags, pendingThreadFlagTooltip } from './extensions';
import {
  hostName,
  hostOf,
  hostOffline,
  hostsSnapshot,
  subscribeHostDirectory,
  subscribeHosts,
} from './hosts';
import { warpAccent } from './warpStyle';
import { handleSidebarKeyDown } from './sidebarCollapse';
import { SpinnersActive } from './threadSpinner';
import type { Thread, ThreadActivity, Warp } from './types';

export const THREAD_TOOLTIP_DELAY_MS = 250;

export function SidebarTooltips({ children }: { children: ReactNode }) {
  const nav = useRef<HTMLElement>(null);
  // Activity reconnects layout effects on reveal. Start at the top as a fresh list would.
  useLayoutEffect(() => {
    const list = nav.current!;
    if (list.hasAttribute('data-scrolled')) {
      list.scrollTop = 0;
      list.removeAttribute('data-scrolled');
    }
  }, []);
  useThreadTooltips(nav);
  return (
    <nav
      ref={nav}
      aria-label="Threads"
      // Takes focus from code only, when a moved thread's controls went (`sidebarFocusTarget`).
      tabIndex={-1}
      // Marked while scrolled, for the fade at its top edge; set directly, so scrolling renders nothing.
      onScroll={(event) => {
        event.currentTarget.toggleAttribute('data-scrolled', event.currentTarget.scrollTop > 0);
      }}
      onKeyDown={(event) => {
        handleSidebarKeyDown(event.currentTarget, event.nativeEvent);
      }}
    >
      {children}
    </nav>
  );
}

export function useThreadTooltips(container: RefObject<HTMLElement | null>, enabled = true) {
  useEffect(() => {
    if (!enabled) return;
    const element = container.current!;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let active: HTMLElement | undefined;
    let anchorElement: HTMLElement | undefined;
    let warmUntil = 0;
    const leave = () => {
      clearTimeout(timer);
      anchorElement = undefined;
      if (active) {
        if (active.isConnected) active.hidePopover();
        active = undefined;
        warmUntil = performance.now() + THREAD_TOOLTIP_DELAY_MS;
      }
    };
    const insideTooltip = (target: EventTarget | null) =>
      active?.hasAttribute('data-interactive') && target instanceof Node && active.contains(target);
    const dismiss = (event?: Event) => {
      if (event?.type === 'scroll' && event.target instanceof Element) {
        const popover = anchorElement?.closest('[popover]');
        if (
          !event.target.contains(anchorElement ?? null) ||
          (popover && !popover.contains(event.target))
        )
          return;
      }
      if (
        event?.type === 'keydown' &&
        active?.hasAttribute('data-interactive') &&
        event instanceof KeyboardEvent &&
        event.key !== 'Escape'
      )
        return;
      if (event && ['pointerdown', 'scroll'].includes(event.type) && insideTooltip(event.target))
        return;
      leave();
      warmUntil = 0;
    };
    const trigger = (target: EventTarget | null) =>
      target instanceof Element && !target.closest('[data-tooltip]')
        ? target.closest<HTMLElement>(
            '.thread-select[aria-describedby], .thread-host[aria-describedby], .status-link-thread[aria-describedby], .pr-status-token[aria-describedby], .thread-wait-chip[aria-describedby]',
          )
        : null;
    const enter = (event: MouseEvent | FocusEvent) => {
      if (insideTooltip(event.target)) {
        clearTimeout(timer);
        return;
      }
      const row = trigger(event.target);
      if (!row || row === trigger(event.relatedTarget)) return;
      leave();
      anchorElement = row;
      const describes = row.getAttribute('aria-describedby')!;
      const show = () => {
        // The row may have been re-rendered since the pointer arrived; the
        // trigger that now describes the same tooltip is the anchor.
        const live = row.isConnected
          ? row
          : element.querySelector<HTMLElement>(`[aria-describedby="${CSS.escape(describes)}"]`);
        if (!live) return;
        anchorElement = live;
        const tooltip = document.getElementById(describes);
        if (!tooltip) return;
        const bounds = (element.closest('.sidebar') ?? live).getBoundingClientRect();
        const anchor = live.getBoundingClientRect();
        const right = window.innerWidth - bounds.right - 16;
        const left = bounds.left - 16;
        const placeLeft = right < 320 && left > right;
        const width = Math.min(320, placeLeft ? left : right);
        if (width <= 0) return;
        tooltip.style.width = `${width}px`;
        tooltip.style.maxHeight = `${Math.max(0, window.innerHeight - 16)}px`;
        tooltip.showPopover();
        const rect = tooltip.getBoundingClientRect();
        const top = anchor.top + (anchor.height - rect.height) / 2;
        tooltip.style.left = `${placeLeft ? bounds.left - rect.width - 8 : bounds.right + 8}px`;
        tooltip.style.top = `${Math.max(8, Math.min(top, window.innerHeight - rect.height - 8))}px`;
        active = tooltip;
      };
      if (performance.now() < warmUntil) show();
      else timer = setTimeout(show, THREAD_TOOLTIP_DELAY_MS);
    };
    const exit = (event: MouseEvent | FocusEvent) => {
      if (insideTooltip(event.relatedTarget)) return;
      if (trigger(event.target) === trigger(event.relatedTarget) && !insideTooltip(event.target))
        return;
      if (active?.hasAttribute('data-interactive') && event.type === 'mouseout') {
        clearTimeout(timer);
        timer = setTimeout(leave, THREAD_TOOLTIP_DELAY_MS);
      } else leave();
    };
    element.addEventListener('mouseover', enter);
    element.addEventListener('mouseout', exit);
    element.addEventListener('focusin', enter);
    element.addEventListener('focusout', exit);
    window.addEventListener('keydown', dismiss, true);
    window.addEventListener('pointerdown', dismiss, true);
    window.addEventListener('scroll', dismiss, true);
    window.addEventListener('resize', dismiss);
    window.addEventListener('blur', dismiss);
    return () => {
      dismiss();
      element.removeEventListener('mouseover', enter);
      element.removeEventListener('mouseout', exit);
      element.removeEventListener('focusin', enter);
      element.removeEventListener('focusout', exit);
      window.removeEventListener('keydown', dismiss, true);
      window.removeEventListener('pointerdown', dismiss, true);
      window.removeEventListener('scroll', dismiss, true);
      window.removeEventListener('resize', dismiss);
      window.removeEventListener('blur', dismiss);
    };
  }, [container, enabled]);
}

interface ThreadTooltipDetailsProps {
  id?: string;
  thread: Pick<Thread, 'id' | 'title'> & Partial<Thread>;
  status: string;
  statusIcon?: ReactNode;
  indicator?: string;
  details?: string[];
  warp?: Warp | null;
  edits?: ThreadActivity;
  pendingFlags?: ReadonlySet<string>;
}

export function ThreadTooltip(
  props: ThreadTooltipDetailsProps | { id: string; children: ReactNode },
) {
  const interactive = 'children' in props;
  const [open, setOpen] = useState(false);
  return (
    <div
      id={props.id ?? (!interactive ? `thread-tooltip-${props.thread.id}` : undefined)}
      className="thread-tooltip"
      role="tooltip"
      popover="manual"
      data-interactive={interactive ? '' : undefined}
      onToggle={interactive ? undefined : (event) => setOpen(event.newState === 'open')}
    >
      {interactive ? props.children : <ThreadTooltipDetails {...props} open={open} />}
    </div>
  );
}

// Keep the description in the DOM for aria-describedby. Only the visible host
// line follows latency samples, without rebuilding badges and other details.
function TooltipHost({ thread, open }: { thread: Pick<Thread, 'host'>; open: boolean }) {
  const read = () => {
    const hosts = hostsSnapshot();
    if (!hosts.config.hosts.length) return null;
    const link = hostOf(thread, hosts);
    const suffix = hostOffline(link)
      ? ' · offline'
      : open && link?.state === 'connected' && link.rttMs !== undefined
        ? ` · ${link.rttMs} ms`
        : '';
    return `Runs on ${hostName(thread, hosts)}${suffix}`;
  };
  const line = useSyncExternalStore(open ? subscribeHosts : subscribeHostDirectory, read, read);
  return line && <div>{line}</div>;
}

function ThreadTooltipDetails({
  open,
  thread,
  status,
  statusIcon,
  indicator,
  details = [],
  warp,
  edits,
  pendingFlags,
}: ThreadTooltipDetailsProps & { open: boolean }) {
  const lines = [
    thread.delegate && 'Acts for you',
    ...activeThreadFlags(thread.flags).map((flag) =>
      pendingFlags?.has(flag.id) ? pendingThreadFlagTooltip(flag) : flag.tooltip,
    ),
    ...activeThreadBadges(thread).map((badge) => badge.tooltip),
    ...grantLines(thread.allowed),
    thread.hold && `Hold: ${thread.hold}`,
    thread.movedTo &&
      `${thread.movedTo.pending ? 'Moving' : 'Moved'} to ${thread.movedTo.name} · Read-only here`,
    edits?.edits &&
      `+${edits.added.toLocaleString()} −${edits.removed.toLocaleString()} · ${edits.files.length.toLocaleString()} ${edits.files.length === 1 ? 'file' : 'files'} (recorded edits, not a Git diff)`,
    [thread.model, thread.effort].filter(Boolean).join(' · '),
    thread.lastUsedAt && `Last used ${new Date(thread.lastUsedAt).toLocaleString()}`,
    ...details,
  ].filter(Boolean);
  return (
    <>
      <strong>{thread.title}</strong>
      <div className="thread-tooltip-status">
        <SpinnersActive.Provider value={open}>{statusIcon}</SpinnersActive.Provider>
        {status}
      </div>
      {(warp !== undefined || thread.warp === null) && (
        <div className="thread-tooltip-warp">
          {warp && (
            <span
              className="thread-tooltip-swatch"
              style={{ '--warp': warpAccent(warp) } as CSSProperties}
            />
          )}
          {warp ? `Warp: ${warp.name}` : 'no warp'}
        </div>
      )}
      {indicator && indicator.toLocaleLowerCase() !== status.toLocaleLowerCase() && (
        <div>{indicator}</div>
      )}
      <TooltipHost thread={thread} open={open} />
      {lines.map((line, index) => (
        <div key={index}>{line}</div>
      ))}
    </>
  );
}
