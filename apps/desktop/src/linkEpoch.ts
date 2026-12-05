import type { AttachState } from './HostChip';

/**
 * The window's connection epoch: a count that moves each time the window's
 * link comes back (a connect or reconnect that leaves it able to take calls)
 * and each time a linked host syncs. It lives outside React, moved by the
 * events themselves as they arrive (`useAttachState`'s `river-pilot-attach`
 * listener, the window's `river-pilot-peer-synced` one), so a reconnect is counted
 * however React batches the states between: a link that dropped and came back
 * inside one render still moves it.
 *
 * An edit its host answered as one that may have run waits for the epoch to
 * move (`App`'s intent queue) rather than for a render that saw the link away.
 */
let epoch = 0;
/** The moves of `epoch` that were the window's own link coming back (`linkReturns`). */
let returns = 0;
/** Whether the last state the window's link reported takes calls. */
let reachable = true;

/** Whether the window's link, in `state`, takes calls: this machine's own daemon, or a linked one done syncing. */
export function attachReachable(state: AttachState): boolean {
  return state.state === 'local' || (state.state === 'connected' && !state.syncing);
}

/** The window's link reported `state`: the epoch moves when it comes back. */
export function noteAttach(state: AttachState) {
  const now = attachReachable(state);
  if (now && !reachable) {
    epoch += 1;
    returns += 1;
  }
  reachable = now;
}

/** A linked host synced: the epoch moves. */
export function noteSync() {
  epoch += 1;
}

/** The current connection epoch. */
export function linkEpoch(): number {
  return epoch;
}

/**
 * How many times the window's own link has come back: the epoch without a
 * linked host's syncs. What the window does when its link comes back runs
 * when this moved since it last ran, so a reconnect React renders as one
 * state still runs it.
 */
export function linkReturns(): number {
  return returns;
}
