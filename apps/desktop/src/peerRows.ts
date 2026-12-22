import type { WorkRun } from './WorkBlock';
import type { Item, PeerKind } from './types';
import { messageOf } from './userMessage';

/** Consecutive peer items from one thread that carry the same text, such as
 * a reply delivered as the result of several requests and as a watch digest,
 * or a single request from another thread or the reply that answers it. */
export interface PeerRow {
  kind: 'peers';
  id: string;
  /** The other thread: the sender, or the caller a reply answers. */
  from: string;
  items: Item[];
  /** The item whose text covers the others. */
  shown: Item;
  exchange?: 'request' | 'reply';
}

/** Whether an item is a request another thread made or the final reply
 * that answers one; human-addressed items are neither. */
export function peerExchange(item: Item): 'request' | 'reply' | undefined {
  if (item.kind === 'assistant' && item.to) return 'reply';
  if (item.kind === 'user' && messageOf(item).type === 'request') return 'request';
  return undefined;
}

export function exchangeRow(item: Item): PeerRow | undefined {
  const exchange = peerExchange(item);
  const thread = exchange === 'reply' ? item.to : item.from;
  if (!exchange || !thread) return undefined;
  return { kind: 'peers', id: item.id, from: thread, items: [item], shown: item, exchange };
}

/**
 * The ID of the newest outgoing peer reply (`item.kind === 'assistant' && item.to`)
 * in the transcript rows, so single-reply threads always start unfolded and multi-turn
 * peer threads keep the latest deliverable open while folding earlier superseded ones.
 */
export function latestPeerReplyId(
  rows: readonly (
    Item | PeerRow | { kind: 'collapsed'; entries: readonly (Item | PeerRow | WorkRun)[] }
  )[],
): string | undefined {
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i];
    if (row.kind === 'collapsed' || row.kind === 'peers') continue;
    if (peerExchange(row) === 'reply') return row.id;
  }
  return undefined;
}

/** The sender of an event a script posted with `river-pilot daemon send`, alone
 * or as `script:<label>` (`script_event::SENDER`); never a thread id. */
export const SCRIPT_SENDER = 'script';

/** How a row names a script that sent it, or undefined when a thread did. */
export function scriptName(from: string): string | undefined {
  if (from === SCRIPT_SENDER) return 'Script';
  const prefix = `${SCRIPT_SENDER}:`;
  return from.startsWith(prefix) ? `Script ${from.slice(prefix.length)}` : undefined;
}

const peerKindLabel: Record<PeerKind, string> = {
  message: 'message',
  progress: 'progress',
  blocker: 'blocker',
  result: 'result',
  failure: 'failure',
  watch: 'digest',
};

/** The label a peer item shows: `review` for an advisory review, else its kind's. */
export function peerLabel(peer: NonNullable<Item['peer']>): string {
  return peer.review ? 'review' : peerKindLabel[peer.kind];
}

/** The text a peer item reports, with a watch digest's framing removed so its
 * excerpt compares against the reply it excerpts. */
export function peerText(item: Item): string {
  const text = item.text.trim();
  if (item.peer?.kind !== 'watch' || !item.from) return text;
  const subject = text.indexOf(`(${item.from}`);
  if (subject < 0) return text;
  const excerpt = text.indexOf(': ', subject);
  if (excerpt < 0) return text;
  return text.slice(excerpt + 2).replace(/…$/, '');
}

export function peerExcerpt(text: string, limit = 80): string {
  const line = text.replace(/\s+/g, ' ').trim();
  return line.length > limit ? `${line.slice(0, limit).trimEnd()}…` : line;
}

function covers(a: string, b: string): boolean {
  return a.startsWith(b) || b.startsWith(a);
}

function preferred(current: Item, candidate: Item): Item {
  const length = peerText(candidate).length - peerText(current).length;
  if (length !== 0) return length > 0 ? candidate : current;
  return current.peer?.kind === 'watch' && candidate.peer?.kind !== 'watch' ? candidate : current;
}

/**
 * Incremental version of `groupPeers` that reuses settled prefix entries by
 * reference identity when only the tail changes.
 */
export function createPeerGrouper<Entry extends Item | WorkRun>() {
  let prevEntries: readonly Entry[] = [];
  let prevResult: (Entry | PeerRow)[] = [];
  let prevEnd: number[] = [];

  return (entries: Entry[]): (Entry | PeerRow)[] => {
    let common = 0;
    const minLen = Math.min(prevEntries.length, entries.length);
    while (common < minLen && prevEntries[common] === entries[common]) common++;

    if (common === entries.length && common === prevEntries.length) {
      return prevResult;
    }

    let split = 0;
    while (split < prevResult.length && prevEnd[split] <= common) split++;
    while (split > 0 && prevResult[split - 1].kind === 'peers') split--;

    const startIndex = split > 0 ? prevEnd[split - 1] : 0;
    const result: (Entry | PeerRow)[] = split > 0 ? prevResult.slice(0, split) : [];
    const end: number[] = split > 0 ? prevEnd.slice(0, split) : [];

    for (let i = startIndex; i < entries.length; i++) {
      const entry = entries[i];
      if (entry.kind !== 'peer' || !entry.from) {
        result.push(entry);
        end.push(i + 1);
        continue;
      }
      const row = result.at(-1);
      if (
        row?.kind === 'peers' &&
        row.from === entry.from &&
        covers(peerText(row.shown), peerText(entry))
      ) {
        row.items.push(entry);
        row.shown = preferred(row.shown, entry);
        end[end.length - 1] = i + 1;
        continue;
      }
      const fresh: PeerRow = {
        kind: 'peers',
        id: entry.id,
        from: entry.from,
        items: [entry],
        shown: entry,
      };
      result.push(fresh);
      end.push(i + 1);
    }

    prevEntries = entries;
    prevResult = result;
    prevEnd = end;
    return result;
  };
}

export function groupPeers<Entry extends Item | WorkRun>(entries: Entry[]): (Entry | PeerRow)[] {
  const result: (Entry | PeerRow)[] = [];
  for (const entry of entries) {
    if (entry.kind !== 'peer' || !entry.from) {
      result.push(entry);
      continue;
    }
    const row = result.at(-1);
    if (
      row?.kind === 'peers' &&
      row.from === entry.from &&
      covers(peerText(row.shown), peerText(entry))
    ) {
      row.items.push(entry);
      row.shown = preferred(row.shown, entry);
      continue;
    }
    const fresh: PeerRow = {
      kind: 'peers',
      id: entry.id,
      from: entry.from,
      items: [entry],
      shown: entry,
    };
    result.push(fresh);
  }
  return result;
}
