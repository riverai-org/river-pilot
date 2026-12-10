import { fetchWhenSubscribed } from './subscribed';
import {
  lazy,
  memo,
  Suspense,
  useContext,
  type CSSProperties,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
} from 'react';
import { NavigationContext, type NavigationEntry } from './navigation';
import { listen } from '@tauri-apps/api/event';
import { workflow } from './api';
import { openWebUrl, safeWebUrl } from './openLink';
import { rowsStore } from './rows';
import { useWearsSortie } from './sortie/worn';
import { DestinationHeader } from './DestinationHeader';
import { overviewSummary } from './destinations';
import { NeedsYou } from './NeedsYou';
import { OverviewCards, OverviewThreads } from './Overview';
import { HostsBlock } from './HostsBlock';
import { hostsSnapshot } from './hosts';
import { OrphanDrafts } from './OrphanDrafts';
import { StatusStats } from './StatusStats';
import { isIdle, isRunning } from './threadStatus';
import { PrIcon } from './ThreadPullRequests';
import { warpAccent } from './warpStyle';
import { Timestamp } from './Timestamp';
import { ThreadChip } from './ThreadChip';
import { useThreadTooltips } from './ThreadTooltip';
import type {
  ActivityCursor,
  ActivityEvent,
  ActivityPart,
  NeedsHuman,
  StatusActivity,
  StatusStats as Totals,
  Thread,
  ThreadActivity,
  Warp,
} from './types';
import type { LinkFiles } from './workspace';
import { CAP } from './statusBoardCap';

/** Sortie's picture of the fleet, which only a window wearing Sortie loads. */
const OverviewDisplay = lazy(() => import('./sortie/OverviewDisplay'));

const PAGE_SIZE = 100;
/** How long a first load waits for every host before showing this daemon's own page. */
const LOCAL_FIRST_MS = 150;
const ROW_HEIGHT = 32;
const NEEDS_HEIGHT_KEY = 'river-pilot-status-needs-height';
const MIN_NEEDS_HEIGHT = 48;
const MIN_HISTORY_HEIGHT = 160;
const OVERSCAN = 5;
/** Characters of a row's source text it keeps, as a linked host already clips them. */
const SOURCE_CHARS = 500;
/** How long a catch-up pass that failed or left a host unread waits before the next, at first and at most. */
const CATCH_UP_MIN_MS = 1_000;
const CATCH_UP_MAX_MS = 30_000;
/** How far above the viewport the top of the list counts as in view, so pages load early. */
const PAGE_AHEAD = `${ROW_HEIGHT * OVERSCAN}px 0px 0px 0px`;
/** How long a page that brought nothing new waits before it is asked for again. */
const STALL_RETRY_MS = 10_000;
const kinds: Record<ActivityEvent['kind'], string> = {
  created: 'Created',
  spawn: 'Spawned',
  move: 'Moved',
  dissolve: 'Dissolved',
  retire: 'Retired',
  pr_open: 'Opened',
  pr_merge: 'Merged',
  resolved: 'Resolved',
  question: 'Asked',
  reply: 'Replied',
  milestone: 'Recorded',
  commit: 'Committed',
  head: 'Git',
  worktree: 'Checked out',
  merge: 'Merge',
};

type BottomEdge = { gap: number; height: number; top: number; content: number };

function bottomEdge(element: HTMLElement, content: number): BottomEdge {
  return {
    gap: content - element.scrollTop - (element.clientHeight || 480),
    height: element.clientHeight,
    top: element.scrollTop,
    content,
  };
}

function placeTop(element: HTMLElement, top: number, content: number): BottomEdge {
  element.scrollTop = Math.max(0, top);
  return bottomEdge(element, content);
}

// Returns the requested gap, not the clamped one, so a later resize can still reach it.
function placeBottom(element: HTMLElement, gap: number, content: number): BottomEdge {
  element.scrollTop = Math.max(0, content - (element.clientHeight || 480) - gap);
  return { gap, height: element.clientHeight, top: element.scrollTop, content };
}

/** What a history row's parts open: the board's own callbacks. */
interface StatusLinks {
  openEvent(event: ActivityEvent): void;
  openThread(threadId: string, itemId?: string, needId?: string): void;
  openWarp(id: string): void;
  openMilestone(threadId: string, id: string): void;
  fail(error: unknown): void;
}

function part(
  value: ActivityPart,
  event: ActivityEvent,
  index: number,
  { openEvent, openThread, openWarp, openMilestone, fail }: StatusLinks,
) {
  const activate = () => {
    switch (value.target ?? value.kind) {
      case 'thread':
        if (!value.id) fail(new Error(`Thread ${value.label} has no ID`));
        else if (index === 0) openThread(value.threadId ?? value.id);
        else if (value.id === event.recordThreadId) openEvent(event);
        else openThread(value.threadId ?? value.id, value.itemId ?? undefined);
        break;
      case 'record':
        openEvent(event);
        break;
      case 'warp':
        if (value.id) openWarp(value.id);
        else fail(new Error(`Warp ${value.label} has no ID`));
        break;
      case 'milestone':
        if (value.threadId && value.id) openMilestone(value.threadId, value.id);
        else fail(new Error(`Result ${value.id} has no owning thread or ID`));
        break;
      case 'question':
      case 'reply':
        if (value.threadId) openThread(value.threadId, value.itemId ?? value.id);
        else fail(new Error(`Question ${value.id} has no owning thread`));
        break;
    }
  };
  const linkKind = value.target ?? (value.kind !== 'text' ? value.kind : undefined);
  if (value.kind === 'thread')
    return (
      <ThreadChip
        key={index}
        thread={value}
        data-part-kind="thread"
        data-link-kind={linkKind}
        onClick={activate}
      />
    );
  const warp = value.kind === 'warp' ? value.warp : undefined;
  const className =
    value.kind !== 'text'
      ? `message-reference status-link status-link-${value.kind}`
      : index === 1
        ? `status-text status-verb status-verb-${event.kind}`
        : `status-text${index === 0 ? ' status-actor' : ''}`;
  const props = {
    className: `${className}${warp ? ' status-warp-cue' : ''}`,
    style: warp ? ({ '--warp': warpAccent(warp) } as CSSProperties) : undefined,
    title: value.title ?? value.label,
    'data-part-kind': value.kind,
    'data-link-kind': linkKind,
    'data-link-id': value.id,
  };
  if (value.kind === 'text' && !value.target)
    return (
      <span key={index} {...props}>
        {value.label}
      </span>
    );
  if (value.kind === 'pr') {
    const prUrl = safeWebUrl(value.url);
    if (!prUrl) {
      return (
        <span key={index} {...props}>
          <PrIcon tone={value.state?.toLowerCase() ?? 'unknown'} />
          <span>{value.label}</span>
        </span>
      );
    }
    return (
      <a
        key={index}
        {...props}
        href={prUrl}
        rel="noopener noreferrer"
        onClick={(event) => {
          event.preventDefault();
          void openWebUrl(prUrl).catch(fail);
        }}
      >
        <PrIcon tone={value.state?.toLowerCase() ?? 'unknown'} />
        <span>{value.label}</span>
      </a>
    );
  }
  return (
    <button
      key={index}
      type="button"
      {...props}
      onClick={() => {
        activate();
      }}
    >
      <span>{value.label}</span>
    </button>
  );
}

const sentence = (event: ActivityEvent, links: StatusLinks) =>
  event.parts.map((value, index) => part(value, event, index, links));

/**
 * A history row's sentence. A row holds its frozen record, so its chips
 * render again when its record or the board's callbacks change, not when
 * the row moves.
 */
const StatusSentence = memo(function StatusSentence({
  event,
  ...links
}: { event: ActivityEvent } & StatusLinks) {
  return <div className="status-sentence">{sentence(event, links)}</div>;
});

/**
 * A history row, at `index` in Live history. It renders again when its
 * record, place, size of set or focus changes, not each time the board
 * renders for a scroll or a page. Its time's title names today or
 * yesterday, so the time mounts again when `day` turns.
 */
const StatusRow = memo(function StatusRow({
  event,
  index,
  top,
  setSize,
  tabbable,
  day,
  focus,
  ...links
}: {
  event: ActivityEvent;
  index: number;
  top: number;
  setSize: number;
  tabbable: boolean;
  day: string;
  focus(id: string): void;
} & StatusLinks) {
  return (
    <li
      data-status-id={event.id}
      data-status-kind={event.kind}
      aria-posinset={index + 1}
      aria-setsize={setSize}
      tabIndex={tabbable ? 0 : -1}
      className="status-event"
      style={{ top, height: ROW_HEIGHT }}
      onFocus={() => focus(event.id)}
    >
      <Timestamp key={day} at={event.at} format="time" />
      <StatusSentence event={event} {...links} />
    </li>
  );
});

/** Where Live history's viewport stands, and the rows it was placed over. */
interface Scroll {
  top: number;
  height: number;
  rows: ActivityEvent[];
}

/**
 * The rows to mount, `[start, end)` in `rows`: those in view and `OVERSCAN`
 * more on each side. Between a change to `rows` and the layout effect that
 * places them, the old scroll position would pick rows the placement then
 * drops, so such a render keeps the rows the view was placed over, where
 * they now sit, and mounts no other; before the first placement, none.
 */
function mountedRows({ top, height, rows: placed }: Scroll, rows: ActivityEvent[]) {
  const offset = Math.max(0, height - placed.length * ROW_HEIGHT);
  const start = Math.max(0, Math.floor((top - offset) / ROW_HEIGHT) - OVERSCAN);
  const end = Math.min(placed.length, Math.ceil((top + height - offset) / ROW_HEIGHT) + OVERSCAN);
  if (placed === rows) return [start, end];
  const first = start < end ? rows.findIndex((event) => event.id === placed[start].id) : -1;
  return first < 0 ? [0, 0] : [first, Math.min(rows.length, first + end - start)];
}

export function StatusBoard({
  needs,
  threads,
  warps,
  selectedThreadId,
  active = true,
  focusEvent,
  openEvent,
  openThread,
  filesOf,
  openWarp,
  openMilestone,
  fail,
  page = false,
  activity,
}: {
  /** Shown as the Overview destination: no Needs you section, which is the Inbox there. */
  page?: boolean;
  /** Each thread's edits, for the Overview's Changes column. */
  activity?: Record<string, ThreadActivity>;
  needs: NeedsHuman[];
  threads: Thread[];
  warps: Warp[];
  selectedThreadId?: string;
  active?: boolean;
  focusEvent?: ActivityEvent;
  openEvent(event: ActivityEvent): void;
  openThread(threadId: string, itemId?: string, needId?: string): void;
  /** Where the files a Needs-you card links to resolve and open; the Overview page lists no cards. */
  filesOf?(threadId: string): LinkFiles;
  openWarp(id: string): void;
  openMilestone(threadId: string, id: string): void;
  fail(error: unknown): void;
}) {
  const board = useRef<HTMLElement>(null);
  const sortie = useWearsSortie();
  useThreadTooltips(board, active);
  const pinned = useRef(true);
  const viewport = useRef<HTMLDivElement>(null);
  const { report, busy, error, more, refresh, trim, catchUp, jump } = useStatusActivity(active);
  const links = { openEvent, openThread, openWarp, openMilestone, fail };
  // StatusStats, HostsBlock and NeedsYou are memo components and the totals
  // keep their identity, so a scroll does not render them. OrphanDrafts is not:
  // it reads drafts saved without a notice, so it reads again on each render.
  const stats = useMemo(
    () => report && withThreadCounts(report.stats, threads, needs),
    [report, threads, needs],
  );
  const navigation = useContext(NavigationContext);
  const entry = navigation?.entry;
  const restored = useRef<NavigationEntry>(undefined);
  const savedScroll = entry?.view?.status;
  const { rows: events, behind } = useSyncExternalStore(
    subscribeShown,
    snapshotShown,
    snapshotShown,
  );
  const split = useRef<HTMLDivElement>(null);
  const detail = useRef<HTMLElement>(null);
  const bottom = useRef<BottomEdge>({ gap: 0, height: 0, top: 0, content: 0 });
  const anchor = useRef<{ id: string; offset: number }>(undefined);
  const [scroll, setScroll] = useState<Scroll>({ top: 0, height: 480, rows: [] });
  const offset = Math.max(0, scroll.height - events.length * ROW_HEIGHT);
  const previousLayout = useRef({ events, offset });
  const [needsHeight, setNeedsHeight] = useState<number | null>(() => {
    const saved = localStorage.getItem(NEEDS_HEIGHT_KEY);
    return saved !== null && Number.isFinite(Number(saved))
      ? Math.max(MIN_NEEDS_HEIGHT, Number(saved))
      : null;
  });
  const [splitLayout, setSplitLayout] = useState({
    midpoint: MIN_NEEDS_HEIGHT,
    max: MIN_NEEDS_HEIGHT,
  });
  const maxNeedsHeight = splitLayout.max;
  const height = Math.max(
    MIN_NEEDS_HEIGHT,
    Math.min(needsHeight ?? splitLayout.midpoint, maxNeedsHeight),
  );
  const drag = useRef<{ y: number; height: number }>(undefined);
  const resizeNeeds = (value: number) =>
    setNeedsHeight(Math.max(MIN_NEEDS_HEIGHT, Math.min(maxNeedsHeight, value)));
  useEffect(() => {
    if (needsHeight === null) localStorage.removeItem(NEEDS_HEIGHT_KEY);
    else localStorage.setItem(NEEDS_HEIGHT_KEY, String(needsHeight));
  }, [needsHeight]);
  const [focused, setFocused] = useState<string>();
  const pendingFocus = useRef<string>(undefined);
  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || !active) return;
    const old = previousLayout.current;
    previousLayout.current = { events, offset };
    const content = offset + events.length * ROW_HEIGHT;
    const anchored = anchor.current && events.findIndex((event) => event.id === anchor.current?.id);
    const markPlaced = () =>
      setScroll({ top: element.scrollTop, height: element.clientHeight || 480, rows: events });
    if (savedScroll && restored.current !== entry) {
      if (!report) {
        markPlaced();
        return;
      }
      const index = events.findIndex((event) => event.id === savedScroll.id);
      const reachable = report.before && !report.stalled && events.length + PAGE_SIZE < CAP;
      if (!savedScroll.pinned && savedScroll.id && index < 0 && reachable) {
        markPlaced();
        return;
      }
      anchor.current =
        !savedScroll.pinned && savedScroll.id && index >= 0
          ? { id: savedScroll.id, offset: savedScroll.offset }
          : undefined;
      bottom.current = savedScroll.pinned
        ? placeBottom(element, 0, content)
        : placeTop(
            element,
            index >= 0
              ? offset + index * ROW_HEIGHT - savedScroll.offset
              : report.before
                ? 0
                : savedScroll.top,
            content,
          );
      const needs = split.current?.querySelector('.status-needs');
      if (needs) needs.scrollTop = savedScroll.needsTop;
      pinned.current = savedScroll.pinned ?? false;
      restored.current = entry;
    } else if (anchor.current && typeof anchored === 'number' && anchored >= 0) {
      bottom.current = placeTop(
        element,
        offset + anchored * ROW_HEIGHT - anchor.current.offset,
        content,
      );
    } else if (pinned.current) {
      bottom.current = placeBottom(element, 0, content);
    } else {
      const edge = bottom.current;
      const top = edge.content - (edge.height || 480) - edge.gap;
      const index = Math.max(0, Math.floor((top - old.offset) / ROW_HEIGHT));
      const anchor = old.events[index];
      const next = anchor ? events.findIndex((event) => event.id === anchor.id) : -1;
      const shift = next >= 0 ? (next - index) * ROW_HEIGHT + offset - old.offset : 0;
      bottom.current = placeBottom(element, edge.gap + content - edge.content - shift, content);
    }
    markPlaced();
  }, [events, offset, scroll.height, active, savedScroll, entry, report]);
  useEffect(() => {
    if (
      active &&
      restored.current !== entry &&
      savedScroll?.id &&
      report?.before &&
      !report.stalled &&
      !busy &&
      !error &&
      events.length + PAGE_SIZE < CAP &&
      !events.some((event) => event.id === savedScroll.id)
    )
      more();
  }, [active, entry, savedScroll, report, busy, error, events, more]);
  const listTop = useRef<HTMLDivElement>(null);
  const [topVisible, setTopVisible] = useState(false);
  const retryStalled = useRef(false);
  const [stallRetries, setStallRetries] = useState(0);
  useEffect(() => {
    const element = viewport.current;
    const target = listTop.current;
    if (!element || !target || !active) return;
    const observer = new IntersectionObserver(
      (entries) => {
        const visible = entries.some((entry) => entry.isIntersecting);
        if (visible) retryStalled.current = true;
        setTopVisible(visible);
      },
      { root: element, rootMargin: PAGE_AHEAD },
    );
    observer.observe(target);
    return () => {
      observer.disconnect();
      setTopVisible(false);
    };
  }, [active]);
  useEffect(() => {
    if (!active || !topVisible || !report?.before || busy || error) return;
    if ((viewport.current?.scrollTop ?? 0) > ROW_HEIGHT * OVERSCAN) return;
    if (report.stalled && !retryStalled.current) {
      const timer = setTimeout(() => {
        retryStalled.current = true;
        setStallRetries((count) => count + 1);
      }, STALL_RETRY_MS);
      return () => clearTimeout(timer);
    }
    retryStalled.current = false;
    more();
  }, [active, topVisible, scroll.top, report, busy, error, more, stallRetries]);
  useLayoutEffect(() => {
    if (focusEvent) detail.current?.focus();
  }, [focusEvent]);
  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || !active || element.clientHeight === bottom.current.height) return;
    const index = anchor.current
      ? events.findIndex((event) => event.id === anchor.current?.id)
      : -1;
    bottom.current =
      anchor.current && index >= 0
        ? placeTop(
            element,
            offset + index * ROW_HEIGHT - anchor.current.offset,
            bottom.current.content,
          )
        : placeBottom(element, bottom.current.gap, bottom.current.content);
  });
  useLayoutEffect(() => {
    const element = viewport.current;
    if (!element || !active) return;
    const measure = () => {
      if (element.clientHeight !== bottom.current.height && !anchor.current)
        bottom.current = placeBottom(element, bottom.current.gap, bottom.current.content);
      setScroll((scroll) => ({
        ...scroll,
        top: element.scrollTop,
        height: element.clientHeight || 480,
      }));
      if (split.current?.clientHeight && board.current) {
        const boardBounds = board.current.getBoundingClientRect();
        const splitBounds = split.current.getBoundingClientRect();
        const handle = split.current.querySelector('.status-resizer');
        if (!handle) return;
        const handleHeight = handle.getBoundingClientRect().height;
        setSplitLayout({
          midpoint: Math.round(
            boardBounds.height / 2 - (splitBounds.top - boardBounds.top) - handleHeight / 2,
          ),
          max: Math.max(
            MIN_NEEDS_HEIGHT,
            split.current.clientHeight - MIN_HISTORY_HEIGHT - handleHeight,
          ),
        });
      }
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    if (split.current) observer.observe(split.current);
    return () => observer.disconnect();
  }, [active]);
  const [start, end] = mountedRows(scroll, events);
  const focusedIndex = events.findIndex((event) => event.id === focused);
  const day = new Date().toDateString();
  const rendered = Array.from({ length: Math.max(0, end - start) }, (_, index) => start + index);
  if (focusedIndex >= 0 && (focusedIndex < start || focusedIndex >= end)) {
    rendered.push(focusedIndex);
    rendered.sort((a, b) => a - b);
  }
  // Trims from where the view stands, known once the layout effect placed the rows.
  const placed = scroll.rows === events;
  useEffect(() => {
    if (active && placed) trim(start, end);
  }, [active, placed, start, end, events, trim]);
  const atEnd = offset + events.length * ROW_HEIGHT - scroll.top - scroll.height <= 2;
  useEffect(() => {
    if (active && behind && behind < CAP && atEnd && !busy) catchUp();
  }, [active, behind, atEnd, busy, catchUp]);
  useLayoutEffect(() => {
    if (!pendingFocus.current) return;
    const row = [
      ...(viewport.current?.querySelectorAll<HTMLElement>('[data-status-id]') ?? []),
    ].find((row) => row.dataset.statusId === pendingFocus.current);
    if (row) {
      row.focus({ preventScroll: true });
      pendingFocus.current = undefined;
    }
  }, [focused, start, end]);

  function key(event: KeyboardEvent<HTMLDivElement>) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const row = (event.target as HTMLElement).closest<HTMLElement>('[data-status-id]');
    const index = row ? events.findIndex((item) => item.id === row.dataset.statusId) : -1;
    if (index < 0) return;
    if (event.key === 'Enter' && event.target === row) {
      event.preventDefault();
      openEvent(events[index]);
      return;
    }
    const next = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: events.length - 1 }[
      event.key
    ];
    if (next === undefined) return;
    event.preventDefault();
    const target = Math.max(0, Math.min(events.length - 1, next));
    const element = viewport.current!;
    const top = offset + target * ROW_HEIGHT;
    const height = element.clientHeight || scroll.height;
    if (top < element.scrollTop) element.scrollTop = top;
    else if (top + ROW_HEIGHT > element.scrollTop + height)
      element.scrollTop = top + ROW_HEIGHT - height;
    pinned.current = target === events.length - 1;
    pendingFocus.current = events[target].id;
    setFocused(events[target].id);
    setScroll({ top: element.scrollTop, height, rows: events });
  }

  return (
    <section
      ref={board}
      className={page ? 'status-board overview' : 'status-board'}
      aria-label={page ? 'Overview' : 'Status board'}
    >
      {page ? (
        <>
          <DestinationHeader name="Overview" counts={overviewSummary(threads)} />
          <OverviewCards
            threads={threads}
            needs={needs}
            prs={report?.stats.prs}
            open={(destination) =>
              navigation?.history.navigate({
                ...navigation.history.getState().current.location,
                destination,
              })
            }
          />
          {sortie && (
            <Suspense fallback={null}>
              <OverviewDisplay />
            </Suspense>
          )}
        </>
      ) : (
        <>
          <header className="status-heading">
            <h1>Status board</h1>
            <span className="muted">All threads</span>
          </header>
          <StatusStats stats={stats} openThread={openThread} fail={fail} />
          <HostsBlock threads={threads} unreachable={report?.unreachable} />
        </>
      )}
      <div className="status-split" ref={split}>
        {page ? (
          <>
            <OverviewThreads
              threads={threads}
              needs={needs}
              activity={activity}
              openThread={openThread}
            />
            <div className="overview-card overview-hosts">
              <HostsBlock threads={threads} unreachable={report?.unreachable} />
            </div>
          </>
        ) : (
          <>
            <div className="status-needs" id="status-needs" style={{ height }}>
              <div className="status-needs-content">
                <OrphanDrafts fail={fail} />
                <NeedsYou
                  needs={needs}
                  threads={threads}
                  warps={warps}
                  selectedThreadId={selectedThreadId}
                  showEmpty
                  // Seen while the board is the pane's open tab.
                  reportShown={active && !page}
                  openThread={openThread}
                  filesOf={filesOf}
                  fail={fail}
                />
              </div>
            </div>
            <div
              className="status-resizer"
              role="separator"
              tabIndex={0}
              aria-label="Resize Needs you"
              aria-controls="status-needs"
              aria-orientation="horizontal"
              aria-valuemin={MIN_NEEDS_HEIGHT}
              aria-valuemax={maxNeedsHeight}
              aria-valuenow={height}
              aria-valuetext={`${height} pixels`}
              title="Drag to resize Needs you. Arrow keys resize; double-click resets."
              onPointerDown={(event) => {
                if (event.button !== 0) return;
                event.preventDefault();
                event.currentTarget.focus();
                event.currentTarget.setPointerCapture(event.pointerId);
                drag.current = { y: event.clientY, height };
              }}
              onPointerMove={(event) => {
                if (drag.current) resizeNeeds(drag.current.height + event.clientY - drag.current.y);
              }}
              onPointerUp={(event) => {
                drag.current = undefined;
                if (event.currentTarget.hasPointerCapture(event.pointerId))
                  event.currentTarget.releasePointerCapture(event.pointerId);
              }}
              onLostPointerCapture={() => {
                drag.current = undefined;
              }}
              onPointerCancel={() => {
                drag.current = undefined;
              }}
              onDoubleClick={() => setNeedsHeight(null)}
              onKeyDown={(event) => {
                const value = {
                  ArrowUp: height - 16,
                  ArrowDown: height + 16,
                  Home: MIN_NEEDS_HEIGHT,
                  End: maxNeedsHeight,
                }[event.key];
                if (value === undefined) return;
                event.preventDefault();
                resizeNeeds(value);
              }}
            />
          </>
        )}
        <div className="status-history-pane">
          {focusEvent && (
            <section
              ref={detail}
              tabIndex={-1}
              className="status-event-detail"
              aria-label="Activity record"
              data-record-id={focusEvent.id}
            >
              <div className="status-record-heading">
                <strong>{kinds[focusEvent.kind]}</strong>
                <Timestamp at={focusEvent.at} />
              </div>
              <p>{focusEvent.sourceText}</p>
              <div className="status-record-links">{sentence(focusEvent, links)}</div>
            </section>
          )}
          <div className="status-history-heading">
            <h2>Live history</h2>
            {behind >= CAP ? (
              <button
                className="status-history-behind"
                onClick={() => {
                  pinned.current = true;
                  jump();
                }}
              >
                {CAP.toLocaleString('en-US')}+ new — Jump to latest
              </button>
            ) : (
              behind > 0 && (
                <span className="status-history-behind" role="status">
                  {behind >= PAGE_SIZE ? `${PAGE_SIZE}+` : behind} new below
                </span>
              )
            )}
            {error && (
              <div role="alert" className="status-error">
                <span title={error}>{error}</span>
                <button type="button" onClick={refresh}>
                  Retry
                </button>
              </div>
            )}
          </div>
          <div
            ref={viewport}
            className="status-history"
            role="region"
            aria-label="Live history"
            aria-busy={busy}
            onKeyDown={key}
            onScroll={(event) => {
              const element = event.currentTarget;
              const height = element.clientHeight || 480;
              if (
                element.scrollTop !== bottom.current.top &&
                element.clientHeight === bottom.current.height
              )
                anchor.current = undefined;
              if (
                element.scrollTop !== bottom.current.top ||
                element.clientHeight !== bottom.current.height
              )
                bottom.current = bottomEdge(element, offset + events.length * ROW_HEIGHT);
              pinned.current =
                !shown.behind &&
                offset + events.length * ROW_HEIGHT - element.scrollTop - height <= 2;
              following = pinned.current;
              setScroll({ top: element.scrollTop, height, rows: events });
            }}
          >
            <div ref={listTop} className="status-history-top" aria-hidden />
            {report && !events.length && (
              <p className="muted">
                No activity yet. Thread changes, questions, PRs, and results appear here.
              </p>
            )}
            <ol
              aria-label="Activity events"
              className="status-events"
              style={{ height: offset + events.length * ROW_HEIGHT }}
            >
              {rendered.map((index) => {
                const event = events[index];
                return (
                  <StatusRow
                    key={event.id}
                    event={event}
                    index={index}
                    top={offset + index * ROW_HEIGHT}
                    setSize={report?.before ? -1 : events.length}
                    tabbable={focusedIndex < 0 ? index === start : focusedIndex === index}
                    day={day}
                    focus={setFocused}
                    {...links}
                  />
                );
              })}
            </ol>
          </div>
        </div>
      </div>
    </section>
  );
}

/** Where paging for older rows stands, with the last page's totals; it holds no rows. */
let cachedActivity: (StatusActivity & Paging) | undefined;
/** Each host's place in its own history; `null` is past its end. */
type Places = Record<string, ActivityCursor | null>;
/**
 * The rows Live history holds, oldest first, each frozen as first shown,
 * and each host's newest row held (`newest`). While rows newer than those
 * are not held (`behind`: how many a refresh last brought), they are read
 * when the view reaches the bottom. It lasts as long as the window runs.
 */
interface Shown {
  rows: ActivityEvent[];
  newest: Places;
  behind: number;
}
const EMPTY_SHOWN: Shown = { rows: [], newest: {}, behind: 0 };
/** Whether the view follows the newest rows, set as the user scrolls. */
let following = true;
/** When the next catch-up pass may start, and how long the one after a failed pass waits. */
let catchUpAt = 0;
let catchUpWait = CATCH_UP_MIN_MS;
let shown = EMPTY_SHOWN;
const shownListeners = new Set<() => void>();
const subscribeShown = (listener: () => void) => {
  shownListeners.add(listener);
  return () => void shownListeners.delete(listener);
};
const snapshotShown = () => shown;
function show(next: Shown) {
  if (next === shown) return;
  shown = next;
  for (const listener of shownListeners) listener();
}
/** The totals of the last page every live host answered, and when. */
let completeStats: { stats: StatusActivity['stats']; at: number } | undefined;
/** How long a live host's late page keeps the last complete totals on screen. */
const STATS_HOLD_MS = 30_000;
/** How soon the board asks again while it holds those totals. */
const STATS_RETRY_MS = 10_000;

/** Drops the live history kept across status page opens. */
export function forgetStatusActivity() {
  setCachedActivity(undefined);
  stopReading();
  catchUpAt = 0;
  catchUpWait = CATCH_UP_MIN_MS;
  peakRows = 0;
  show(EMPTY_SHOWN);
  completeStats = undefined;
}

const activityListeners = new Set<() => void>();
function setCachedActivity(next: typeof cachedActivity) {
  cachedActivity = next;
  for (const listener of activityListeners) listener();
}
function subscribeActivity(listener: () => void) {
  activityListeners.add(listener);
  return () => {
    activityListeners.delete(listener);
  };
}
const readUnreachable = () => cachedActivity?.unreachable;
/** Hosts the last status page could not read, following each page, for a host list shown outside the board. */
export function useStatusUnreachable() {
  return useSyncExternalStore(subscribeActivity, readUnreachable, readUnreachable);
}
/** How many rows Live history and its paging state hold. */
export const heldStatusRows = () => shown.rows.length + (cachedActivity?.events.length ?? 0);
/** How many rows Live history holds, a read's buffer under way included. */
export const liveStatusRows = () => shown.rows.length + (reading?.rows.length ?? 0);
/** The most rows Live history has held at once, a catch-up pass's buffer included. */
let peakRows = 0;
export const peakStatusRows = () => peakRows;

function useStatusActivity(active: boolean) {
  const [report, setReport] = useState(cachedActivity);
  const [busy, setBusy] = useState(!cachedActivity);
  const [error, setError] = useState('');
  const request = useRef<(older: boolean) => void>(() => {});
  const catchUp = useRef<() => void>(() => {});
  useEffect(() => {
    if (!active) return;
    let stopped = false;
    let loading = false;
    let pending = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let catchUpTimer: ReturnType<typeof setTimeout> | undefined;
    let queued = false;
    const schedule = () => {
      if (stopped || timer) return;
      timer = setTimeout(() => {
        timer = undefined;
        void load(false);
      }, 120);
    };
    const load = async (older: boolean) => {
      if (stopped || (older && !cachedActivity?.before)) return;
      if (loading) {
        if (!older) pending = true;
        return;
      }
      loading = true;
      if (older || !cachedActivity) setBusy(true);
      setError('');
      try {
        const previous = cachedActivity;
        const merged = workflow<StatusActivity>('', 'status_activity', {
          ...(!older || previous?.cursor
            ? { ...(older ? { cursor: previous!.cursor } : {}), paged: true }
            : { before: previous!.before }),
          limit: PAGE_SIZE,
          hosts: true,
        });
        if (!previous) {
          const early = setTimeout(() => {
            void workflow<StatusActivity>('', 'status_activity', {
              local: true,
              limit: PAGE_SIZE,
            }).then(
              (local) => {
                if (stopped || cachedActivity) return;
                show(arrive(shown, shownHistory(local), false, local.host, true));
                setCachedActivity({
                  ...local,
                  events: [],
                  peerEvents: undefined,
                  before: null,
                  local: true,
                });
                setReport(cachedActivity);
                setBusy(false);
              },
              () => {},
            );
          }, LOCAL_FIRST_MS);
          void merged.finally(() => clearTimeout(early)).catch(() => {});
        }
        const admit = older || (!shown.behind && (following || shown.rows.length < CAP));
        const mine = admit && !older ? claimReading() : undefined;
        const page = await merged;
        const read = mine ? await readToShown(page, previous?.host, mine) : undefined;
        const current = cachedActivity;
        if (stopped || (older && current !== previous) || read === null) return;
        const before = shown;
        if (read?.over) show({ ...shown, behind: CAP });
        else
          show(
            arrive(
              shown,
              read?.rows ?? shownHistory(page),
              older,
              page.host ?? previous?.host,
              admit,
            ),
          );
        const paging = nextPaging(current, page, older, shown !== before);
        const late = (page.unreachable ?? []).some((host) =>
          hostsSnapshot().hosts.some(
            (link) => link.name === host.name && link.state === 'connected',
          ),
        );
        if (!late) completeStats = { stats: page.stats, at: Date.now() };
        const held =
          late && completeStats && Date.now() - completeStats.at < STATS_HOLD_MS
            ? completeStats.stats
            : undefined;
        clearTimeout(retry);
        if (held) retry = setTimeout(schedule, STATS_RETRY_MS);
        setCachedActivity({
          host: page.host ?? previous?.host,
          events: [],
          stats: held ?? page.stats,
          ...paging,
          unreachable: page.unreachable,
        });
        setReport(cachedActivity);
      } catch (error) {
        if (!stopped) setError(`Could not load status history: ${String(error)}`);
      } finally {
        loading = false;
        if (queued) {
          queued = false;
          void pass();
        }
        if (!stopped) {
          setBusy(false);
          if (pending) {
            pending = false;
            schedule();
          }
        }
      }
    };
    request.current = (older) => void load(older);
    const pass = async () => {
      if (stopped) return;
      const early = catchUpAt - Date.now();
      if (early > 0) {
        clearTimeout(catchUpTimer);
        catchUpTimer = setTimeout(() => void pass(), early);
        return;
      }
      if (loading) {
        queued = true;
        return;
      }
      loading = true;
      const mine = claimReading();
      let wait = 0;
      try {
        const read = await catchUpPass(cachedActivity?.host, mine);
        if (stopped || !read) return;
        const { rows, stuck, over } = read;
        if (over) {
          show({ ...shown, behind: CAP });
          return;
        }
        const behind = shown.behind;
        show(arrive(shown, rows, false, cachedActivity?.host, true));
        peakRows = Math.max(peakRows, shown.rows.length);
        if (stuck) {
          show({ ...shown, behind: Math.max(behind, 1) });
          wait = catchUpWait;
        }
      } catch {
        wait = catchUpWait;
      } finally {
        loading = false;
        if (!stopped && !mine.ended) {
          if (reading === mine) reading = undefined;
          catchUpWait = wait ? Math.min(2 * wait, CATCH_UP_MAX_MS) : CATCH_UP_MIN_MS;
          catchUpAt = Date.now() + wait;
          clearTimeout(catchUpTimer);
          if (wait) catchUpTimer = setTimeout(() => void pass(), wait);
          if (pending) {
            pending = false;
            schedule();
          }
        }
      }
    };
    catchUp.current = () => void pass();
    const listeners = [listen('river-pilot-needs-human', schedule)];
    const stopRows = rowsStore.onChanges((changes) => {
      if (
        changes.everything ||
        ['threads', 'items', 'warps', 'journal', 'prs', 'human_decisions', 'milestones'].some(
          (table) => changes.touched.has(table),
        )
      )
        schedule();
    });
    for (const listener of listeners)
      void listener.catch((error) => {
        if (!stopped) setError(`Could not subscribe to status history: ${String(error)}`);
      });
    fetchWhenSubscribed(
      listeners,
      () => void load(false),
      () => !stopped,
    );
    return () => {
      stopped = true;
      stopReading();
      stopRows();
      clearTimeout(timer);
      clearTimeout(retry);
      clearTimeout(catchUpTimer);
      for (const listener of listeners)
        void listener.then(
          (stop) => stop(),
          () => {},
        );
    };
  }, [active]);
  const [actions] = useState(() => ({
    more: () => request.current(true),
    refresh: () => request.current(false),
    trim: (start: number, end: number) => {
      const paging = trimmed(start, end);
      if (!paging) return;
      setCachedActivity(paging);
      setReport(paging);
    },
    catchUp: () => catchUp.current(),
    jump: () => {
      forgetStatusActivity();
      following = true;
      request.current(false);
    },
  }));
  return { report, busy, error, ...actions };
}

/** Records already frozen, so a buffered record is not frozen again. */
const frozen = new WeakSet<ActivityEvent>();
/** `event` as Live history keeps it: what its row shows, frozen at first sight. */
function freeze(event: ActivityEvent): ActivityEvent {
  if (frozen.has(event)) return event;
  const record = {
    id: event.id,
    at: event.at,
    cursor: event.cursor,
    kind: event.kind,
    host: event.host,
    actorThread: event.actorThread,
    actorKind: event.actorKind,
    journalId: event.journalId,
    recordThreadId: event.recordThreadId,
    itemId: event.itemId,
    parts: event.parts,
    sourceText: event.sourceText.slice(0, SOURCE_CHARS),
  };
  frozen.add(record);
  return record;
}

/**
 * Every host's rows in `page`, oldest first. An older daemon sends its
 * peers' newest rows apart as `peerEvents`, merged here.
 */
export function shownHistory(page: StatusActivity): ActivityEvent[] {
  const ids = new Set(page.events.map((event) => event.id));
  return [...page.events, ...(page.peerEvents ?? []).filter((event) => !ids.has(event.id))].sort(
    compareRows,
  );
}

/** Oldest first, by time, then host, then each host's own order. */
function compareRows(left: ActivityEvent, right: ActivityEvent) {
  return (
    Date.parse(left.at) - Date.parse(right.at) ||
    (left.host ?? '').localeCompare(right.host ?? '') ||
    left.cursor.source - right.cursor.source ||
    left.cursor.id - right.cursor.id
  );
}

/** Negative when `left` is the older place, as the daemon orders them. */
function order(left: ActivityCursor, right: ActivityCursor) {
  return (
    Date.parse(left.at) - Date.parse(right.at) || left.source - right.source || left.id - right.id
  );
}

const hostOf = (event: ActivityEvent, own: string | undefined) => event.host ?? own ?? '';

const questionKey = (event: ActivityEvent) =>
  event.kind === 'question' && event.itemId ? `${event.recordThreadId}|${event.itemId}` : undefined;

/**
 * `shown` after `incoming` arrives: shown rows keep their record and place;
 * only rows not shown join, frozen. An older page goes above the first row.
 * From a refresh, a row older than the first row goes above it and every
 * other row below the last. A question already shown is not shown again,
 * and between new copies of one question this host's wins over a peer's
 * (its replica holds the item).
 */
function arrive(
  shown: Shown,
  incoming: ActivityEvent[],
  older: boolean,
  own: string | undefined,
  admit: boolean,
): Shown {
  const { rows, newest } = shown;
  const ids = new Set(rows.map((event) => event.id));
  const held = new Set(rows.map(questionKey));
  const unseen = incoming.filter((event) => !ids.has(event.id));
  const mine = new Set(unseen.filter((event) => event.host === undefined).map(questionKey));
  const fresh = unseen
    .filter((event) => {
      const key = questionKey(event);
      return !key || (!held.has(key) && !(event.host !== undefined && mine.has(key)));
    })
    .sort(compareRows);
  if (!admit) return fresh.length > shown.behind ? { ...shown, behind: fresh.length } : shown;
  if (!fresh.length) return shown.behind && !older ? { ...shown, behind: 0 } : shown;
  const reached = { ...newest };
  for (const event of fresh) {
    const host = hostOf(event, own);
    const place = reached[host];
    if (!place || (order(event.cursor, place) > 0 && !(older && shown.behind)))
      reached[host] = event.cursor;
  }
  const frozen = fresh.map(freeze);
  if (older || !rows.length) return { ...shown, rows: [...frozen, ...rows], newest: reached };
  const top = frozen.filter((event) => compareRows(event, rows[0]) < 0);
  const bottom = frozen.filter((event) => compareRows(event, rows[0]) >= 0);
  return { rows: [...top, ...rows, ...bottom], newest: reached, behind: 0 };
}

/**
 * Keeps Live history at `CAP` rows. Past it, the oldest rows go while they
 * lie at least two pages above `start`, and each host's paging place moves
 * to just past its newest dropped row in that host's own order (a late row
 * can sit above newer ones), so reading older pages brings every one back.
 * Otherwise the newest rows go while they lie at least two pages below
 * `end`; each host's newest held row, or just before its oldest dropped row
 * when none is held, becomes where a later read toward the bottom stops. A
 * host dropped whole earlier keeps that place. Returns the new paging state
 * when it changed.
 */
function trimmed(start: number, end: number): (StatusActivity & Paging) | undefined {
  const paging = cachedActivity;
  const { rows } = shown;
  const excess = rows.length - CAP;
  if (!paging || excess <= 0) return;
  const own = paging.host;
  const extreme = (events: ActivityEvent[], newer: boolean) => {
    const by: Places = {};
    for (const event of events) {
      const host = hostOf(event, own);
      const place = by[host];
      if (!place || order(event.cursor, place) > 0 === newer) by[host] = event.cursor;
    }
    return by;
  };
  if (start - 2 * PAGE_SIZE < excess) {
    const kept = rows.slice(0, Math.max(end + 2 * PAGE_SIZE, rows.length - excess));
    const owed = shown.behind > 0;
    const newest: Places = owed ? { ...shown.newest } : { ...shown.newest, ...extreme(kept, true) };
    for (const [host, place] of Object.entries(extreme(rows.slice(kept.length), false))) {
      const from = { ...place!, id: place!.id - 1 };
      const outstanding = newest[host];
      if (!owed || !outstanding || order(from, outstanding) < 0) newest[host] = from;
    }
    show({ rows: kept, newest, behind: Math.max(shown.behind, rows.length - kept.length) });
    return;
  }
  const places: Places = { ...paging.cursor };
  for (const [host, place] of Object.entries(extreme(rows.slice(0, excess), true)))
    places[host] = { ...place!, id: place!.id + 1 };
  show({ ...shown, rows: rows.slice(excess) });
  return {
    ...paging,
    stalled: false,
    cursor: paging.cursor ? places : paging.cursor,
    before:
      places[own ?? ''] ??
      (paging.cursor ? (Object.values(places).find(Boolean) ?? null) : paging.before),
  };
}

/**
 * One catch-up pass: the newest page, then every row between it and the
 * rows already shown, all published at once.
 */
async function catchUpPass(own: string | undefined, mine: Reading) {
  const page = await workflow<StatusActivity>('', 'status_activity', {
    paged: true,
    limit: PAGE_SIZE,
    hosts: true,
  });
  return readToShown(page, own, mine);
}

/**
 * Every row between `page`, the newest page, and the rows already shown,
 * read per host in one pass and frozen as read. A host is read while it
 * answered, has a shown row, has more, and the rows read do not reach back
 * past its newest shown row: no row of that host at or before it, and the
 * page's oldest row not older than it. A host that stops answering, or
 * every open host when a read moves none of their places, is left out, its
 * rows with it (`stuck`), so its newest shown row stays where the next read
 * starts. A failed read fails
 * the pass, keeping nothing. A pass whose next read would take its buffer
 * past `CAP` gives up (`over`) and returns nothing.
 */
async function readToShown(page: StatusActivity, own: string | undefined, mine: Reading) {
  if (mine.ended) return null;
  const host = page.host ?? own;
  const toward = shown.newest;
  const rows = mine.rows;
  rows.push(...shownHistory(page).map(freeze));
  const left = new Set<string>();
  const oldest = page.events.at(-1);
  const places = (from: StatusActivity) => from.cursor ?? { [host ?? '']: from.before ?? null };
  let from = page;
  const gone = new Set((page.unreachable ?? []).map((link) => link.host ?? link.name));
  let open = Object.keys(places(page)).filter((key) => {
    const place = toward[key];
    return !!place && (gone.has(key) || !(oldest && Date.parse(oldest.at) < Date.parse(place.at)));
  });
  for (;;) {
    peakRows = Math.max(peakRows, shown.rows.length + rows.length);
    const away = new Set((from.unreachable ?? []).map((link) => link.host ?? link.name));
    const before = places(from);
    open = open.filter((key) => {
      const place = toward[key];
      if (away.has(key)) left.add(key);
      return (
        !away.has(key) &&
        !!before[key] &&
        !rows.some((event) => hostOf(event, host) === key && order(event.cursor, place!) <= 0)
      );
    });
    if (!open.length) break;
    if (rows.length + PAGE_SIZE > CAP) {
      rows.length = 0;
      if (reading === mine) reading = undefined;
      return { rows: [], stuck: false, over: true };
    }
    from = await workflow<StatusActivity>('', 'status_activity', {
      ...(from.cursor
        ? { paged: true, cursor: Object.fromEntries(open.map((key) => [key, before[key]])) }
        : { before: from.before }),
      limit: PAGE_SIZE,
      hosts: true,
    });
    if (mine.ended) return null;
    rows.push(...shownHistory(from).map(freeze));
    const moved = (key: string) =>
      JSON.stringify(places(from)[key]) !== JSON.stringify(before[key]);
    if (!open.some(moved)) for (const key of open) left.add(key);
    open = open.filter((key) => !left.has(key));
  }
  if (reading === mine) reading = undefined;
  return {
    rows: rows.filter((event) => !left.has(hostOf(event, host))),
    stuck: left.size > 0,
    over: false,
  };
}

/** A read toward the shown rows: what it has buffered, and whether it was ended. */
interface Reading {
  rows: ActivityEvent[];
  ended?: boolean;
}
/** The one read toward the shown rows under way. */
let reading: Reading | undefined;
/** Ends the read under way, if any: it returns nothing and its buffer is let go. */
function stopReading() {
  if (reading) {
    reading.rows.length = 0;
    reading.ended = true;
  }
  reading = undefined;
}
/** Ends the read under way and makes a new one the read under way. */
function claimReading(): Reading {
  stopReading();
  return (reading = { rows: [] });
}
/**
 * Where paging for older rows stands: `stalled` when an older page brought
 * nothing new and left the place where it was; `local` while only the
 * local-first page has arrived.
 */
interface Paging {
  stalled?: boolean;
  local?: boolean;
}

/**
 * The paging place after `page` arrives. The first page and older pages
 * move it; a refresh joins rows below and leaves it, except that a host it
 * names for the first time, such as one linked since, pages from there.
 */
function nextPaging(
  previous: (StatusActivity & Paging) | undefined,
  page: StatusActivity,
  older: boolean,
  added: boolean,
): Pick<StatusActivity, 'before' | 'cursor'> & Paging {
  if (previous && !previous.local && !older) {
    const known = previous.cursor ?? {};
    const joined = Object.entries(page.cursor ?? {}).filter(([host]) => !(host in known));
    return {
      before: previous.before ?? joined.find(([, place]) => place)?.[1] ?? null,
      cursor: joined.length ? { ...Object.fromEntries(joined), ...known } : previous.cursor,
      stalled: previous.stalled,
    };
  }
  return {
    before: page.before,
    cursor: page.cursor,
    stalled:
      older &&
      !added &&
      JSON.stringify([page.before, page.cursor]) ===
        JSON.stringify([previous?.before, previous?.cursor]),
  };
}

/**
 * The totals with every thread count taken from the threads and Needs-you
 * questions this window holds, so the counts come from one snapshot. Waiting
 * is a thread that waits or has a pending blocking question, as the daemon
 * counts it.
 */
function withThreadCounts(stats: Totals, threads: Thread[], needs: NeedsHuman[]): Totals {
  const asking = new Set(
    needs.flatMap((need) =>
      !need.dismissed &&
      (need.kind === 'question' || (need.question && need.question.request?.blocking !== false))
        ? [need.threadId]
        : [],
    ),
  );
  const live = threads.filter((thread) => thread.placement !== 'retired');
  const running = live.filter((thread) => isRunning(thread.status));
  const waiting = live.filter((thread) => thread.status === 'waiting' || asking.has(thread.id));
  const parts = (details: NonNullable<Totals['details']>, list: Thread[]) =>
    list.map((thread) => {
      const reported = [...details.running, ...details.waiting].find(
        (part) => (part.threadId ?? part.id) === thread.id,
      );
      return {
        ...reported,
        kind: 'thread' as const,
        id: thread.id,
        threadId: thread.id,
        label: reported?.label ?? thread.title,
        title: reported?.title ?? thread.title,
        status: thread.status,
      };
    });
  return {
    ...stats,
    threads: {
      ...stats.threads,
      running: running.length,
      waiting: waiting.length,
      idle: live.filter((thread) => isIdle(thread.status)).length,
    },
    details: stats.details && {
      ...stats.details,
      running: parts(stats.details, running),
      waiting: parts(stats.details, waiting),
    },
  };
}
