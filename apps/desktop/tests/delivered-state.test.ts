import { describe, expect, it } from 'vitest';
import {
  emptyDelivered,
  modeOf,
  reduceDelivered,
  SETTLED_KEPT,
  type DeliveredEvent,
  type DeliveredState,
  type Settling,
} from '../src/deliveredState';
import type { Delivery, PendingSend } from '../src/outbox';

const thread = 'thread';
const id = 'message';

function form(text: string, delivery: Delivery = 'steer', message = id): PendingSend {
  return {
    item: { id: message, threadId: thread, kind: 'user', state: 'complete', text },
    state: 'delivered',
    delivery,
  };
}

const sent = form('as the window sent it', 'queue');
/** Another message on the same queue, so a listing without this one is not empty. */
const other = form('another message', 'queue', 'other');

const listed = (...sends: PendingSend[]): DeliveredEvent => ({
  kind: 'listed',
  sends,
  sending: new Set(),
});
const capability = (settling: Settling): DeliveredEvent => ({
  kind: 'capability',
  threadId: thread,
  settling,
});
const delivered = (send = sent): DeliveredEvent => ({ kind: 'delivered', id, send, at: 0 });

const run = (events: DeliveredEvent[], state = emptyDelivered) =>
  events.reduce(reduceDelivered, state);

/** What the window shows of the message: its text and placement, or null once settled. */
function shown(state: DeliveredState) {
  const entry = state.messages.get(id);
  return entry ? [entry.send.item.text, entry.send.delivery] : null;
}

/**
 * The reports a window gets, in any order, about a message it delivered:
 * a bootstrap's snapshot, a peer read's snapshot with an edit heard during
 * it, the queue row going as the agent takes it, the owner's link dropping,
 * coming back older or newer, and a grace passing.
 */
const reports: Record<string, DeliveredEvent> = {
  bootstrap: listed(form('as the bootstrap listed it')),
  refresh: listed(form('as the snapshot listed it', 'queue'), form('as edited during the read')),
  removal: listed(other),
  disconnect: capability(undefined),
  older: capability('legacy'),
  newer: capability('signal'),
  expiry: { kind: 'expired', id },
};

/**
 * The spec, kept apart from the reducer: a listing with the message gives
 * it its last listed form, or settles it under an older owner; a listing
 * without it changes nothing; a capability report sets the mode, and an
 * unknown one keeps the last known; a grace settles it under an older owner.
 */
function expected(
  model: { shown: (string | Delivery)[] | null; mode: Settling },
  report: string,
): { shown: (string | Delivery)[] | null; mode: Settling } {
  const event = reports[report];
  if (event.kind === 'capability')
    return { ...model, mode: event.settling === undefined ? model.mode : event.settling };
  if (!model.shown) return model;
  if (event.kind === 'expired') return model.mode === 'legacy' ? { ...model, shown: null } : model;
  if (event.kind === 'listed') {
    const mine = event.sends.filter((send) => send.item.id === id);
    if (!mine.length) return model;
    if (model.mode === 'legacy') return { ...model, shown: null };
    const last = mine[mine.length - 1];
    return { ...model, shown: [last.item.text, last.delivery] };
  }
  return model;
}

function* orders(names: string[]): Generator<string[]> {
  if (names.length <= 1) {
    yield names;
    return;
  }
  for (const [index, name] of names.entries())
    for (const rest of orders([...names.slice(0, index), ...names.slice(index + 1)]))
      yield [name, ...rest];
}

describe('every order of the reports about a delivered message', () => {
  it.each([undefined, 'signal'] as const)(
    'shows the form and mode the spec says after each step, starting %s',
    (initial) => {
      let checked = 0;
      for (const order of orders(Object.keys(reports))) {
        let state = run([capability(initial), delivered()]);
        let model: { shown: (string | Delivery)[] | null; mode: Settling } = {
          shown: [sent.item.text, sent.delivery],
          mode: initial,
        };
        for (const [step, report] of order.entries()) {
          state = reduceDelivered(state, reports[report]);
          model = expected(model, report);
          const at = `${order.slice(0, step + 1).join(' → ')}`;
          expect(shown(state), at).toEqual(model.shown);
          expect(modeOf(state, thread), at).toBe(model.mode);
          checked += 1;
        }
      }
      expect(checked).toBe(5040 * 7);
    },
  );
});

describe('the sequences that each lost a message or its form', () => {
  const table: [string, DeliveredEvent[], ReturnType<typeof shown>, Settling][] = [
    [
      'a peer read: the snapshot lists an edit, and the row goes while it is read',
      [capability('signal'), delivered(), listed(form('edited while away'), other)],
      ['edited while away', 'steer'],
      'signal',
    ],
    [
      'a peer read: the snapshot lists an edit, a newer edit and the row going are heard during it',
      [
        capability('signal'),
        delivered(),
        listed(form('edited while away', 'queue'), form('edited again'), other),
      ],
      ['edited again', 'steer'],
      'signal',
    ],
    [
      'a bootstrap: the snapshot lists an edit, then a buffered event drops the row',
      [capability('signal'), delivered(), listed(form('edited while away')), listed(other)],
      ['edited while away', 'steer'],
      'signal',
    ],
    [
      'a listing heard before the delivery: it is delivered in the listed form',
      [
        capability('signal'),
        { kind: 'listed', sends: [form('listed first')], sending: new Set([id]) },
        delivered(),
      ],
      ['listed first', 'steer'],
      'signal',
    ],
    [
      'a link that drops: the last known mode holds, and the listing only updates the form',
      [capability('signal'), delivered(), capability(undefined), listed(form('edited'))],
      ['edited', 'steer'],
      'signal',
    ],
    [
      'an owner that goes back to an older daemon: its listing settles the message',
      [capability('signal'), delivered(), capability('legacy'), listed(form('edited'))],
      null,
      'legacy',
    ],
    [
      'an owner that goes back to an older daemon: a grace settles the message',
      [capability('signal'), delivered(), capability('legacy'), { kind: 'expired', id }],
      null,
      'legacy',
    ],
    [
      'an owner the window never could tell: a grace keeps the message',
      [delivered(), capability(undefined), { kind: 'expired', id }],
      [sent.item.text, sent.delivery],
      undefined,
    ],
    [
      'an owner that comes back newer after an older one: a listing updates the form',
      [capability('legacy'), delivered(), capability('signal'), listed(form('edited'))],
      ['edited', 'steer'],
      'signal',
    ],
    [
      'its item: settled, and neither a listing nor a delivery shows it again',
      [
        capability('signal'),
        delivered(),
        { kind: 'received', ids: [id] },
        listed(form('listed late')),
        delivered(),
      ],
      null,
      'signal',
    ],
    [
      'a cancel heard before the delivery: never shown',
      [capability('signal'), { kind: 'canceled', ids: [id] }, delivered()],
      null,
      'signal',
    ],
    [
      'the owner says it is gone: settled',
      [
        capability('signal'),
        delivered(),
        {
          kind: 'outcomes',
          threadId: thread,
          outcomes: { [id]: 'gone' },
          accepted: false,
          at: 0,
          grace: 10,
        },
        delivered(),
      ],
      null,
      'signal',
    ],
    [
      'the owner says it took it, once: kept until a grace after',
      [
        capability('signal'),
        delivered(),
        {
          kind: 'outcomes',
          threadId: thread,
          outcomes: { [id]: 'accepted' },
          accepted: true,
          at: 0,
          grace: 10,
        },
        {
          kind: 'outcomes',
          threadId: thread,
          outcomes: { [id]: 'accepted' },
          accepted: true,
          at: 9,
          grace: 10,
        },
      ],
      [sent.item.text, sent.delivery],
      'signal',
    ],
    [
      'the owner says it took it, twice a grace apart: settled',
      [
        capability('signal'),
        delivered(),
        {
          kind: 'outcomes',
          threadId: thread,
          outcomes: { [id]: 'accepted' },
          accepted: true,
          at: 0,
          grace: 10,
        },
        {
          kind: 'outcomes',
          threadId: thread,
          outcomes: { [id]: 'accepted' },
          accepted: true,
          at: 10,
          grace: 10,
        },
      ],
      null,
      'signal',
    ],
    [
      'its thread goes: settled, and the mode forgotten',
      [capability('signal'), delivered(), { kind: 'threadsGone', threads: [thread] }],
      null,
      undefined,
    ],
    [
      'a view listing it under an older owner: settled',
      [capability('legacy'), delivered(), { kind: 'listedIds', ids: [id] }],
      null,
      'legacy',
    ],
    [
      'a view listing it under a newer owner: kept',
      [capability('signal'), delivered(), { kind: 'listedIds', ids: [id] }],
      [sent.item.text, sent.delivery],
      'signal',
    ],
  ];

  it.each(table)('%s', (_, events, form, mode) => {
    const state = run(events);
    expect(shown(state)).toEqual(form);
    expect(modeOf(state, thread)).toBe(mode);
  });
});

describe('the bookkeeping', () => {
  it('returns the same state for a report that changes nothing', () => {
    const state = run([capability('signal'), delivered()]);
    for (const event of [
      listed(),
      listed(other),
      capability(undefined),
      capability('signal'),
      { kind: 'received', ids: [] },
      { kind: 'expired', id },
      { kind: 'listedIds', ids: [id] },
      { kind: 'threadsGone', threads: [] },
    ] satisfies DeliveredEvent[])
      expect(reduceDelivered(state, event)).toBe(state);
  });

  it('forgets a listed form once the window no longer sends the message', () => {
    const state = run([{ kind: 'listed', sends: [form('listed')], sending: new Set([id]) }]);
    expect(run([{ kind: 'keepListed', keep: new Set([id]) }], state).listedBefore.has(id)).toBe(
      true,
    );
    expect(run([{ kind: 'keepListed', keep: new Set() }], state).listedBefore.has(id)).toBe(false);
  });

  it(`remembers the newest ${SETTLED_KEPT} settled messages`, () => {
    const ids = Array.from({ length: SETTLED_KEPT + 1 }, (_, index) => `settled-${index}`);
    const state = run([{ kind: 'received', ids }]);
    expect(state.settled.size).toBe(SETTLED_KEPT);
    expect(state.settled.has(ids[0])).toBe(false);
    expect(state.settled.has(ids[SETTLED_KEPT])).toBe(true);
  });
});
