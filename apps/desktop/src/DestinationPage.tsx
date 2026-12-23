import { useRef } from 'react';
import { Activity } from './Activity';
import { LISTED_DESTINATIONS, type Destination } from './destinations';
import { Inbox } from './Inbox';
import { OrphanDrafts } from './OrphanDrafts';
import { PullRequestsPage } from './PullRequestsPage';
import { useThreadTooltips } from './ThreadTooltip';
import type { Item, NeedsHuman, Thread, Warp } from './types';

const NO_ITEMS: readonly Item[] = [];

const icons: Record<Destination, string> = {
  inbox: 'M2.5 9.5 4 3.5h8l1.5 6v3h-11z M2.5 9.5h3.2l.8 1.5h3l.8-1.5h3.2',
  prs: 'M4 5.5v5 M12 10.5V7q0-2.5-3-2.5H7.5 M9 3 7.5 4.5 9 6 M4 2.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3 M4 10.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3 M12 10.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3',
  history: 'M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11 M8 5v3l2 1.5',
};

/** The destinations the sidebar lists. Each opens in the main pane, where the conversation is. */
export function DestinationNav({
  current,
  open,
}: {
  current?: Destination;
  open(destination: Destination): void;
}) {
  return (
    <div className="destinations" role="navigation" aria-label="Destinations">
      {LISTED_DESTINATIONS.map(({ id, name }) => (
        <button
          key={id}
          type="button"
          className="destination"
          data-destination={id}
          aria-current={current === id ? 'page' : undefined}
          title={name}
          onClick={() => open(id)}
        >
          <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
            <path
              d={icons[id]}
              fill="none"
              stroke="currentColor"
              strokeWidth="1.2"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
          <span>{name}</span>
        </button>
      ))}
    </div>
  );
}

/** One destination in the main pane: its header, then the view it has today. */
export function DestinationPage({
  destination,
  needs = [],
  items = NO_ITEMS,
  threads,
  warps,
  select,
  openNeed,
  dates,
  setDates,
  fail,
}: {
  destination: Destination;
  needs?: NeedsHuman[];
  /** The open items this window holds; the Inbox answers a question or an approval among them. */
  items?: readonly Item[];
  threads: Thread[];
  warps: Warp[];
  select(id: string): void;
  openNeed(threadId: string, itemId?: string, needId?: string): void;
  dates: { from: string; to: string };
  setDates(dates: { from: string; to: string }): void;
  fail(error: unknown): void;
}) {
  const inbox = useRef<HTMLElement>(null);
  useThreadTooltips(inbox, destination === 'inbox');
  return (
    <div className="destination-page" data-destination={destination}>
      {destination === 'inbox' && (
        <section ref={inbox} className="destination-inbox" aria-label="Inbox">
          <Inbox
            needs={needs}
            items={items}
            threads={threads}
            warps={warps}
            openThread={openNeed}
            fail={fail}
          >
            <OrphanDrafts fail={fail} />
          </Inbox>
        </section>
      )}
      {destination === 'prs' && <PullRequestsPage openThread={select} fail={fail} />}
      {destination === 'history' && (
        <Activity page select={select} dates={dates} setDates={setDates} />
      )}
    </div>
  );
}
