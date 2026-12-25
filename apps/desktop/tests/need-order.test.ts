import { expect, it } from 'vitest';
import { byUrgency, type Urgency } from '../src/needOrder';

const card = (id: string, kind: Urgency['kind'], priority?: string) => ({
  id,
  kind,
  priority: priority as Urgency['priority'],
});
const ids = (cards: { id: string }[]) => cards.map((each) => each.id);

it('puts what pauses a thread first, then p0 to p3, then a card without a priority', () => {
  const cards = [
    card('none', 'decision'),
    card('p3', 'decision', 'p3'),
    card('approval', 'approval'),
    card('p0', 'decision', 'p0'),
    card('p2', 'decision', 'p2'),
    card('question', 'question'),
    card('p1', 'pr_approval', 'p1'),
  ];
  expect(ids(cards.sort(byUrgency))).toEqual([
    'approval',
    'question',
    'p0',
    'p1',
    'p2',
    'p3',
    'none',
  ]);
});

it('keeps the order a list gives cards as urgent as each other', () => {
  const cards = [
    card('second-p1', 'decision', 'p1'),
    card('first-none', 'decision'),
    card('first-p1', 'decision', 'p1'),
    // A priority from a newer daemon this build does not know ranks as none, as does an empty one.
    card('unknown', 'decision', 'p9'),
    card('empty', 'decision', ''),
    card('second-none', 'decision'),
  ];
  expect(ids([...cards].sort(byUrgency))).toEqual([
    'second-p1',
    'first-p1',
    'first-none',
    'unknown',
    'empty',
    'second-none',
  ]);
  expect(byUrgency(cards[0], cards[2])).toBe(0);
});

it('ranks a row with no card behind it as a card without a priority', () => {
  expect(byUrgency(undefined, card('none', 'decision'))).toBe(0);
  expect(byUrgency(undefined, card('p3', 'decision', 'p3'))).toBeGreaterThan(0);
  expect(byUrgency(card('p3', 'decision', 'p3'), undefined)).toBeLessThan(0);
});
