/**
 * Client-side decoder for `crates/core/src/reply_delta.rs` replies.
 *
 * A whole reply carries an opaque `token` alongside its sections; passing that
 * token back as `since` yields `{"delta": true, "token", "changes"}` where each
 * entry in `changes` is either `{ value }` or `{ key, rows, order? }`.
 */

type RowChange = {
  key: string;
  rows: Record<string, unknown>[];
  order?: unknown[];
};

type SectionChange = { value: unknown } | RowChange;

export type ReplyDeltaWire<T extends object> =
  | (T & { delta?: false; token?: string })
  | { delta: true; token?: string; changes: Record<string, SectionChange> };

const UNSAFE_SECTION_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

/**
 * Reconstructs the current reply from a whole reply or a `reply_delta` diff
 * against `previous`. Returns `undefined` if a delta arrives without a held
 * `previous` base so the caller can re-request a whole copy without `since`.
 */
export function applyReplyDelta<T extends object>(
  previous: T | undefined,
  wire: ReplyDeltaWire<T>,
): { value: T; token?: string } | undefined {
  if (wire.delta === true) {
    if (!previous) return undefined;
    const next: Record<string, unknown> = { ...(previous as Record<string, unknown>) };
    for (const [section, change] of Object.entries(wire.changes ?? {})) {
      if (UNSAFE_SECTION_KEYS.has(section)) continue;
      if ('value' in change) {
        next[section] = change.value;
        continue;
      }
      const prior = Array.isArray(next[section])
        ? (next[section] as Record<string, unknown>[])
        : [];
      const byKey = new Map<string, Record<string, unknown>>();
      for (const row of prior) byKey.set(String(row[change.key]), row);
      for (const row of change.rows) byKey.set(String(row[change.key]), row);
      next[section] = change.order
        ? change.order
            .map((key) => byKey.get(String(key)))
            .filter((row): row is Record<string, unknown> => row !== undefined)
        : prior.map((row) => byKey.get(String(row[change.key])) ?? row);
    }
    return { value: next as T, token: wire.token };
  }
  const copy = { ...(wire as Record<string, unknown>) };
  const token = typeof copy.token === 'string' ? copy.token : undefined;
  delete copy.token;
  delete copy.delta;
  return { value: copy as T, token };
}
