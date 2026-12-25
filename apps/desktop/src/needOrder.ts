import type { NeedsHuman } from './types';

/** What decides how urgent a card is: what it is and the priority its thread gave it. */
export type Urgency = Pick<NeedsHuman, 'kind' | 'priority'>;

/** A priority's rank, p0 first. One this build does not know ranks as none. */
const RANKS: ReadonlyMap<string, number> = new Map([
  ['p0', 0],
  ['p1', 1],
  ['p2', 2],
  ['p3', 3],
]);
const UNRANKED = RANKS.size;

/** Whether a card holds its thread until the user answers: a question or an approval. */
function pausesThread(need: Urgency | undefined) {
  return need?.kind === 'question' || need?.kind === 'approval';
}

function rank(need: Urgency | undefined) {
  return RANKS.get(need?.priority ?? '') ?? UNRANKED;
}

/**
 * Orders cards most urgent first: one that pauses its thread, then p0 to p3, then one without a
 * priority. Cards as urgent as each other compare equal, so a stable sort keeps each list's own
 * order among them.
 *
 * A card that pauses its thread leads because its thread's work stops until the user answers,
 * which is what p0 means, and the daemon never gives one a priority: ranked by priority alone it
 * would wait below p3, which can wait indefinitely.
 */
export function byUrgency(a: Urgency | undefined, b: Urgency | undefined): number {
  return Number(pausesThread(b)) - Number(pausesThread(a)) || rank(a) - rank(b);
}
