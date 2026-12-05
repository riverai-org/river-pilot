let seq = 1e12;

/**
 * The frame a daemon's change log sends the window for what `event` says
 * happened on the host: a `threads` or `items` row, or the edit totals.
 * Pass it to `plugin:event|emit`. Its seq is above any the host's log will
 * reach, so no real row for the same key replaces it until `forgetHostRows`.
 */
export function hostRows(event) {
  if (event.kind === 'activity')
    return { event: 'river-pilot-activity', payload: { [event.threadId]: event.activity } };
  seq += 1;
  const entry = event.thread
    ? {
        tbl: 'threads',
        key: event.threadId,
        row: { id: event.threadId, body: event.thread },
      }
    : event.item
      ? {
          tbl: 'items',
          key: JSON.stringify([event.threadId, event.item.id]),
          row: {
            thread_id: event.threadId,
            id: event.item.id,
            seq: event.item.seq ?? seq,
            body: event.item,
          },
        }
      : undefined;
  if (!entry) throw new Error(`no host row stands for a ${event.kind} event`);
  return {
    event: 'river-pilot-rows',
    payload: { entries: [{ ...entry, seq, thread: event.threadId }], through: seq },
  };
}

/** The frame a daemon's change log sends for one changed row of `tbl`. */
export function hostRow(tbl, key, thread, row) {
  seq += 1;
  return {
    event: 'river-pilot-rows',
    payload: { entries: [{ tbl, key, thread, seq, row }], through: seq },
  };
}

/** The window reads the host's real rows again, dropping every injected one. */
export const forgetHostRows = { event: 'river-pilot-rebase', payload: null };
