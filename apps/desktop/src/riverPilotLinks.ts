import { getUrlScheme } from './extensions';
import { escapeRegex } from './linkClassifier';
import type { TranscriptCache } from './transcripts';
import type { Item, NeedsHuman, Thread } from './types';

/**
 * A `<scheme>://thread/<threadId>` link (default `river-pilot://`), with an
 * optional `?question=<id>` (the question item's id) or `?need=<id>` (a
 * Needs-you item's id), parsed. "Links into River Pilot" in
 * docs/daemon-and-cli.md documents the format; a link only navigates.
 */
export interface RiverPilotLink {
  threadId: string;
  questionId?: string;
  needId?: string;
}

/** Why a link could not be followed as given, worded for the user. */
export class LinkProblem extends Error {}

/** Parses `raw`, or throws a `LinkProblem` that says what is wrong with it. */
export function parseRiverPilotLink(raw: string, scheme: string = getUrlScheme()): RiverPilotLink {
  const format = `${scheme}://thread/<id>`;
  const escaped = escapeRegex(scheme);
  const text = raw.trim();
  const match = new RegExp(`^${escaped}:\\/\\/([^/?#]*)([^?#]*)(\\?[^#]*)?(#.*)?$`, 'i').exec(text);
  if (!match) {
    throw new LinkProblem(
      new RegExp(`^${escaped}:`, 'i').test(text)
        ? `Not a thread link: expected ${format}.`
        : `That link isn't a ${scheme}:// link.`,
    );
  }
  const [, host, path, query = ''] = match;
  if (host.toLowerCase() === 'pair')
    throw new LinkProblem('That is a phone pairing link: open it on your phone.');
  if (host.toLowerCase() !== 'thread')
    throw new LinkProblem(`Not a thread link: expected ${format}.`);
  const segments = path.split('/').slice(1);
  if (segments.at(-1) === '' && segments.length > 1) segments.pop();
  if (segments.length !== 1 || !segments[0])
    throw new LinkProblem(
      segments.length > 1
        ? `Only a thread id may follow ${scheme}://thread/ in a link.`
        : `Not a thread link: expected ${format}.`,
    );
  const threadId = decoded(segments[0]);
  if (!threadId.trim()) throw new LinkProblem(`Not a thread link: expected ${format}.`);
  const params = new URLSearchParams(query);
  const one = (name: string, what: string) => {
    const values = params.getAll(name);
    if (values.length > 1) throw new LinkProblem(`The link names more than one ${what}.`);
    if (values.length && !values[0].trim()) throw new LinkProblem(`The link's ${name}= is empty.`);
    return values[0];
  };
  const questionId = one('question', 'question');
  const needId = one('need', 'Needs-you item');
  return {
    threadId,
    ...(questionId ? { questionId } : {}),
    ...(needId ? { needId } : {}),
  };
}

function decoded(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    throw new LinkProblem("The link isn't encoded correctly.");
  }
}

/**
 * Where a link goes in this window. `thread` opens the thread, at `itemId`
 * when the link names something that waits on the user; `find` is a
 * question to look for in the thread's history before saying what became
 * of it. `needs` opens Needs you, for a thread this window does not hold.
 * `notice` says, in one line, what went differently from what the link asked.
 */
export type LinkPlan =
  | {
      kind: 'thread';
      threadId: string;
      itemId?: string;
      needId?: string;
      find?: string;
      notice?: string;
    }
  | { kind: 'needs'; notice: string };

/** Whether `need` waits on the user to answer item `id`. */
function waitsOn(need: NeedsHuman, id: string): boolean {
  if (need.question) return need.question.id === id && need.question.state === 'pending';
  return (need.kind === 'question' || need.kind === 'approval') && need.itemId === id;
}

/** The item a Needs-you item opens at: its pending question, or what declared it. */
function needItem(need: NeedsHuman): string | undefined {
  return need.question?.state === 'pending' ? need.question.id : need.itemId;
}

/** Where `link` goes, given the threads and Needs-you items the window holds. */
export function planLink(
  link: RiverPilotLink,
  threads: readonly Pick<Thread, 'id' | 'placement'>[],
  needs: readonly NeedsHuman[],
): LinkPlan {
  const thread = threads.find((each) => each.id === link.threadId);
  if (!thread) {
    return {
      kind: 'needs',
      notice: "That thread isn't here: deleted, or on an unlinked host.",
    };
  }
  const retired = thread.placement === 'retired' ? 'This thread is retired.' : undefined;
  const plan = { kind: 'thread', threadId: thread.id } as const;
  const notice = (...lines: (string | undefined)[]) => {
    const text = lines.filter(Boolean).join(' ');
    return text ? { notice: text } : {};
  };
  const own = needs.filter((need) => need.threadId === thread.id);
  if (link.questionId) {
    const need =
      own.find((each) => each.id === link.needId && waitsOn(each, link.questionId!)) ??
      own.find((each) => waitsOn(each, link.questionId!));
    if (need) return { ...plan, itemId: link.questionId, needId: need.id, ...notice(retired) };
    return { ...plan, find: link.questionId, ...notice(retired) };
  }
  if (link.needId) {
    const need = own.find((each) => each.id === link.needId);
    if (!need)
      return {
        ...plan,
        ...notice(retired, 'That Needs-you item is no longer open.'),
      };
    const itemId = needItem(need);
    return { ...plan, ...(itemId ? { itemId } : {}), needId: need.id, ...notice(retired) };
  }
  return { ...plan, ...notice(retired) };
}

/**
 * What a link's question turned out to be, once looked for in its thread's
 * history: whether to go to it, and what to say about it.
 */
export function questionOutcome(item: Item | undefined): { reveal: boolean; notice?: string } {
  if (!item) return { reveal: false, notice: 'This thread has no question with that id.' };
  if (item.kind === 'question' || item.kind === 'approval') {
    if (item.state === 'pending') return { reveal: true };
    if (item.kind === 'approval')
      return { reveal: true, notice: 'That approval was already decided.' };
    if (item.request?.dismissed)
      return { reveal: true, notice: 'That question was dismissed without an answer.' };
    if (item.request?.skipReason)
      return { reveal: true, notice: 'That question was closed without an answer.' };
    return { reveal: true, notice: 'That question was already answered.' };
  }
  return { reveal: true, notice: 'That link points to a message, not a question.' };
}

/** Thrown by `findTranscriptItem` once the search it ran no longer matters. */
export class Superseded extends Error {}

/**
 * Item `itemId` of `threadId`, read through the transcript cache from the
 * latest page back to the first; undefined when the thread has none. The
 * thread's chat reads the same pages, so they are read once. The search
 * holds the transcript in the cache while it reads, so the pages it read
 * are not evicted under it, and stops, throwing `Superseded`, as soon as
 * `wanted` says it no longer matters.
 */
export async function findTranscriptItem(
  transcripts: Pick<TranscriptCache, 'get' | 'ensure' | 'earlier' | 'subscribe' | 'item'>,
  threadId: string,
  itemId: string,
  wanted: () => boolean = () => true,
): Promise<Item | undefined> {
  const release = transcripts.subscribe(threadId, () => {});
  try {
    if (!wanted()) throw new Superseded();
    // Reads the first page again when an earlier read of it failed.
    if (!transcripts.get(threadId).rows) await transcripts.ensure(threadId);
    let stalled = false;
    for (;;) {
      if (!wanted()) throw new Superseded();
      const state = transcripts.get(threadId);
      const found = state.items.find((item) => item.id === itemId);
      if (found) return found;
      // A thread shown from its rows, even one that became so while a page
      // was read, is read by item, not by page.
      if (state.rows) {
        await transcripts.item(threadId, itemId);
        if (!wanted()) throw new Superseded();
        const read = transcripts.get(threadId);
        // A reread while the item was read voids what it read: read it again.
        if (read.epoch !== state.epoch) continue;
        return read.items.find((item) => item.id === itemId);
      }
      if (state.loaded && state.before === null) return undefined;
      if (!state.loaded && state.error) throw new Error(state.error);
      const before = state.before;
      const count = state.items.length;
      // An older page's earlier failure is read again here, not reported.
      await (state.loaded ? transcripts.earlier(threadId) : transcripts.ensure(threadId));
      const next = transcripts.get(threadId);
      if (next.error) throw new Error(next.error);
      // A read that changed nothing twice running would only repeat itself.
      const moved = next.before !== before || next.items.length !== count;
      if (!moved && stalled) throw new Error('Reading the thread’s history made no progress');
      stalled = !moved;
    }
  } finally {
    release();
  }
}
