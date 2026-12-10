import { useEffect, useRef, useState } from 'react';
import { Activity } from './Activity';
import { workflow } from './api';
import { LISTED_DESTINATIONS, type Destination } from './destinations';
import { Inbox } from './Inbox';
import { MilestoneEditor } from './MilestoneEditor';
import { OrphanDrafts } from './OrphanDrafts';
import { PullRequestsPage } from './PullRequestsPage';
import { StatusBoard } from './StatusBoard';
import { useThreadTooltips } from './ThreadTooltip';
import type {
  ActivityEvent,
  Item,
  Milestone,
  NeedsHuman,
  Thread,
  ThreadActivity,
  ThreadDetails,
  Warp,
} from './types';

const NO_ITEMS: readonly Item[] = [];

const icons: Record<Destination, string> = {
  inbox: 'M2.5 9.5 4 3.5h8l1.5 6v3h-11z M2.5 9.5h3.2l.8 1.5h3l.8-1.5h3.2',
  prs: 'M4 5.5v5 M12 10.5V7q0-2.5-3-2.5H7.5 M9 3 7.5 4.5 9 6 M4 2.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3 M4 10.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3 M12 10.5a1.5 1.5 0 1 0 0 3a1.5 1.5 0 1 0 0-3',
  history: 'M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11 M8 5v3l2 1.5',
  overview: 'M2.5 2.5h4.5v4.5h-4.5z M9 2.5h4.5v4.5H9z M2.5 9h4.5v4.5h-4.5z M9 9h4.5v4.5H9z',
};

/** The sidebar's four destinations. Each opens in the main pane, where the conversation is. */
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
  activity,
  warps,
  selectedThreadId,
  select,
  openNeed,
  openWarp,
  openEvent,
  dates,
  setDates,
  fail,
}: {
  destination: Destination;
  needs?: NeedsHuman[];
  /** The open items this window holds; the Inbox answers a question or an approval among them. */
  items?: readonly Item[];
  threads: Thread[];
  /** Each thread's edits, for the Overview's Changes column. */
  activity?: Record<string, ThreadActivity>;
  warps: Warp[];
  selectedThreadId?: string;
  select(id: string): void;
  openNeed(threadId: string, itemId?: string, needId?: string): void;
  openWarp(id: string): void;
  openEvent(event: ActivityEvent): void;
  dates: { from: string; to: string };
  setDates(dates: { from: string; to: string }): void;
  fail(error: unknown): void;
}) {
  const [result, setResult] = useState<Milestone>();
  const resultRequest = useRef(0);
  useEffect(
    () => () => {
      resultRequest.current++;
    },
    [],
  );
  const openResult = async (threadId: string, id: string) => {
    const request = ++resultRequest.current;
    try {
      const record = await workflow<ThreadDetails>(threadId, 'details', {
        milestones: 'newest',
        milestone: id,
      });
      if (request !== resultRequest.current) return;
      const found = record.milestones.find((each) => each.id === id);
      if (!found) throw new Error(`Result ${id} was not found in thread ${threadId}`);
      setResult(found);
    } catch (error) {
      if (request === resultRequest.current) fail(error);
    }
  };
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
      {destination === 'overview' && (
        <StatusBoard
          page
          activity={activity}
          needs={needs}
          threads={threads}
          warps={warps}
          selectedThreadId={selectedThreadId}
          openEvent={openEvent}
          openThread={openNeed}
          openWarp={openWarp}
          openMilestone={(threadId, id) => void openResult(threadId, id)}
          fail={fail}
        />
      )}
      {result && (
        <MilestoneEditor
          value={result}
          close={() => setResult(undefined)}
          save={async (input) => {
            await workflow(result.threadId, 'milestone', input);
            setResult(undefined);
          }}
        />
      )}
    </div>
  );
}
