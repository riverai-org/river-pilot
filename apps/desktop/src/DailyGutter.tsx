import { fetchWhenSubscribed } from './subscribed';
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { listen } from '@tauri-apps/api/event';
import { backend } from './api';
import { openDaily } from './dailyWriter';
import { transcriptItemElement } from './transcriptAnchor';
import type { DailyMoment as Moment, Item, Thread } from './types';

/** Where a pointer sits: next to its moment, or stacked at an edge. */
export type Placement =
  { moment: Moment; edge: 'top' | 'bottom' } | { moment: Moment; edge?: undefined; y: number };

const ROW = 22;
const GAP = 2;
const STACK = 3;

/**
 * The loaded transcript item a moment belongs to: the daily call that made
 * it, or the last item before it. None when the moment predates every loaded
 * item, so it lies in history that has not been loaded.
 */
export function anchorItem(moment: Moment, items: readonly Item[]): string | undefined {
  let latest: Item | undefined;
  let call: Item | undefined;
  for (const item of items) {
    if (!item.at || item.at > moment.at) continue;
    if (!latest || item.at >= latest.at!) latest = item;
    if (item.kind === 'tool' && item.tool?.name === 'daily' && (!call || item.at >= call.at!))
      call = item;
  }
  const callEnd = call && (call.doneAt ?? call.at!);
  if (call && (call.state === 'running' || (callEnd && callEnd >= moment.at))) return call.id;
  return latest?.id;
}

/**
 * Places pointers: each beside its anchor's top when visible, spread so they
 * do not overlap, otherwise stacked at the edge it lies beyond. `tops` are
 * anchor offsets from the visible area's top, `height` its height.
 */
export function placeMoments(
  moments: Moment[],
  tops: Map<string, number | undefined>,
  height: number,
  heights: Map<string, number> = new Map(),
): Placement[] {
  const placed: Placement[] = [];
  let next = 0;
  for (const moment of moments) {
    const top = tops.get(moment.id);
    const row = Math.max(heights.get(moment.id) ?? 0, ROW - GAP) + GAP;
    if (top === undefined || top < 0) placed.push({ moment, edge: 'top' });
    else if (top > height - ROW) placed.push({ moment, edge: 'bottom' });
    else {
      const y = Math.max(top, next);
      next = y + row;
      placed.push({ moment, y });
    }
  }
  return placed;
}

/**
 * A narrow column beside the transcript with a pointer at each moment this
 * thread wrote to Daily, one per block or subpage. Pointers whose moment is
 * scrolled away, or not yet loaded, stack at the top or bottom edge.
 */
export const DailyGutter = memo(function DailyGutter({
  thread,
  items,
  scroller,
}: {
  thread: Thread;
  items: readonly Item[];
  scroller: RefObject<HTMLDivElement | null>;
}) {
  const [moments, setMoments] = useState<{ thread: string; moments: Moment[] }>();
  const [placed, setPlaced] = useState<Placement[]>([]);
  const [expanded, setExpanded] = useState(false);
  const rail = useRef<HTMLDivElement>(null);
  const id = thread.id;
  // A thread its host has not confirmed has no moments yet; they are read once it is.
  const confirmed = !thread.provisional;

  useEffect(() => {
    if (!confirmed) return;
    let active = true;
    const load = () =>
      backend<Moment[]>('daily_moments', { thread: id }).then(
        (moments) => active && setMoments({ thread: id, moments }),
        // Pointers are supplementary: a failed load leaves the column hidden.
        () => active && setMoments({ thread: id, moments: [] }),
      );
    const stop = listen('river-pilot-daily', () => void load());
    fetchWhenSubscribed(
      [stop],
      () => void load(),
      () => active,
    );
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten());
    };
  }, [id, confirmed]);

  const current = useMemo(() => (moments?.thread === id ? moments.moments : []), [id, moments]);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element || current.length === 0) return;
    const anchors = new Map(current.map((moment) => [moment.id, anchorItem(moment, items)]));
    let frame = 0;
    const measure = () => {
      frame = 0;
      const bounds = element.getBoundingClientRect();
      const tops = new Map<string, number | undefined>();
      for (const moment of current) {
        const item = anchors.get(moment.id);
        const anchor = item ? transcriptItemElement(element, item) : null;
        tops.set(moment.id, anchor ? anchor.getBoundingClientRect().top - bounds.top : undefined);
      }
      // Expanded rows wrap their titles; space them by their real heights.
      const heights = new Map<string, number>();
      if (expanded)
        for (const row of rail.current?.querySelectorAll<HTMLElement>('[data-moment]') ?? [])
          heights.set(row.dataset.moment!, row.offsetHeight);
      setPlaced(placeMoments(current, tops, bounds.height, heights));
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(measure);
    };
    measure();
    element.addEventListener('scroll', schedule, { passive: true });
    const resize = new ResizeObserver(schedule);
    resize.observe(element);
    if (element.firstElementChild) resize.observe(element.firstElementChild);
    return () => {
      element.removeEventListener('scroll', schedule);
      resize.disconnect();
      if (frame) cancelAnimationFrame(frame);
    };
  }, [current, items, scroller, expanded]);

  if (current.length === 0) return null;
  const open = (moment: Moment) => {
    const item = anchorItem(moment, items);
    const anchor = item && scroller.current ? transcriptItemElement(scroller.current, item) : null;
    anchor?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    openDaily(
      moment.kind === 'page'
        ? { date: moment.date, page: moment.id }
        : { date: moment.date, block: moment.id },
    );
  };
  const label = (moment: Moment) => moment.label.trim() || 'Untitled';
  const pointer = (place: Placement) => (
    <button
      key={place.moment.id}
      data-moment={place.moment.id}
      className={`daily-pointer ${place.moment.kind}${place.moment.unread ? ' unread' : ''}`}
      style={place.edge ? undefined : { top: place.y }}
      title={label(place.moment)}
      onClick={() => {
        open(place.moment);
      }}
    >
      <span>{label(place.moment)}</span>
    </button>
  );
  const edge = (side: 'top' | 'bottom') => {
    const stacked = placed.filter((place) => place.edge === side);
    if (stacked.length === 0) return null;
    const shown = side === 'top' ? stacked.slice(-STACK) : stacked.slice(0, STACK);
    const more = stacked.length - shown.length;
    return (
      <div
        className={`daily-pointer-stack ${side}`}
        aria-label={`Daily changes ${side === 'top' ? 'above' : 'below'}`}
      >
        {side === 'top' && more > 0 && <span className="daily-pointer-more">+{more}</span>}
        {shown.map(pointer)}
        {side === 'bottom' && more > 0 && <span className="daily-pointer-more">+{more}</span>}
      </div>
    );
  };
  return (
    <aside className="daily-gutter" aria-label="Daily items from this thread">
      <div
        ref={rail}
        className={`daily-gutter-rail${expanded ? ' expanded' : ''}`}
        onMouseEnter={() => setExpanded(true)}
        onMouseLeave={() => setExpanded(false)}
        onFocus={() => setExpanded(true)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setExpanded(false);
        }}
        // The column overlays the chat; scrolling over it scrolls the chat.
        onWheel={(event) =>
          scroller.current?.scrollBy({
            top: event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY,
          })
        }
      >
        {edge('top')}
        {placed.filter((place) => !place.edge).map(pointer)}
        {edge('bottom')}
      </div>
    </aside>
  );
});
