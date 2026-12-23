import { openNeeds } from './NeedsYou';
import type { NeedsHuman, PullRequest } from './types';

/** The pages that open in the main pane in place of the conversation. */
export const DESTINATIONS = [
  { id: 'inbox', name: 'Inbox' },
  { id: 'prs', name: 'Pull requests' },
  { id: 'history', name: 'History' },
] as const;

export type Destination = (typeof DESTINATIONS)[number]['id'];

/**
 * The pages the sidebar lists. The Inbox is left out for now: what waits on
 * the user is answered in its thread and counted on the thread that acts for
 * them. Its page still opens from a saved place or a link.
 */
export const LISTED_DESTINATIONS = (['prs', 'history'] as const).map((id) =>
  DESTINATIONS.find((each) => each.id === id)!,
);

/** Whether `value` names a page there is: a saved place may name one since removed. */
export function isDestination(value: unknown): value is Destination {
  return DESTINATIONS.some(({ id }) => id === value);
}

/** The page's name, or nothing for a name that is no page (one since removed). */
export function destinationName(destination: string): string | undefined {
  return DESTINATIONS.find(({ id }) => id === destination)?.name;
}

/**
 * What the Inbox holds. `waiting` is the questions and approvals an agent is
 * stopped on: the Inbox count and the Dock badge are both this number.
 * `other` is the rest of the list.
 */
export function inboxCounts(needs: readonly NeedsHuman[] = []): { waiting: number; other: number } {
  const open = openNeeds(needs);
  const waiting = open.filter((need) => need.kind === 'question' || need.kind === 'approval');
  return { waiting: waiting.length, other: open.length - waiting.length };
}

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;
const joined = (parts: (string | false)[]) => parts.filter(Boolean).join(' · ');

export function inboxSummary(needs: readonly NeedsHuman[] = []): string {
  const { waiting, other } = inboxCounts(needs);
  return (
    joined([waiting > 0 && `${waiting} waiting on you`, other > 0 && `${other} to look at`]) ||
    'Nothing is waiting on you'
  );
}

export function pullRequestSummary(prs: readonly PullRequest[]): string {
  const open = prs.filter((pr) => pr.state === 'OPEN');
  const ready = open.filter((pr) => pr.readyToMerge).length;
  return joined([`${open.length} open`, ready > 0 && `${ready} ready to merge`]);
}

export function historySummary(results: number, planned: number): string {
  return joined([plural(results, 'result', 'results'), `${planned} planned`]);
}
