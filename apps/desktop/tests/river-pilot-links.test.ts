import { describe, expect, it, vi } from 'vitest';
import {
  findTranscriptItem,
  LinkProblem,
  parseRiverPilotLink,
  planLink,
  questionOutcome,
  Superseded,
} from '../src/riverPilotLinks';
import {
  createTranscriptCache,
  type TranscriptCacheBudget,
  type TranscriptPage,
} from '../src/transcripts';
import type { Item, NeedsHuman, Thread } from '../src/types';

const THREAD = '7d3c0d52-9f0e-4a43-9b51-3c4cfb1e2a10';

function problem(raw: string): string {
  try {
    parseRiverPilotLink(raw);
  } catch (error) {
    expect(error).toBeInstanceOf(LinkProblem);
    return (error as Error).message;
  }
  throw new Error(`${raw} parsed`);
}

describe('parsing a river-pilot link', () => {
  it('takes the thread, and the question or Needs-you item it names', () => {
    expect(parseRiverPilotLink(`river-pilot://thread/${THREAD}`)).toEqual({ threadId: THREAD });
    expect(parseRiverPilotLink(`river-pilot://thread/${THREAD}?question=q-1`)).toEqual({
      threadId: THREAD,
      questionId: 'q-1',
    });
    const need = `decision:${THREAD}:Which channel, Canary + Stable?`;
    expect(parseRiverPilotLink(`river-pilot://thread/${THREAD}?need=${encodeURIComponent(need)}`)).toEqual({
      threadId: THREAD,
      needId: need,
    });
    expect(parseRiverPilotLink(`river-pilot://thread/${THREAD}?question=q-1&need=n-1`)).toEqual({
      threadId: THREAD,
      questionId: 'q-1',
      needId: 'n-1',
    });
  });

  it('supports custom flavor URL schemes', () => {
    expect(
      parseRiverPilotLink(`river-pilot-custom://thread/${THREAD}?question=q-1`, 'river-pilot-custom'),
    ).toEqual({ threadId: THREAD, questionId: 'q-1' });
    expect(() =>
      parseRiverPilotLink(`river-pilot://thread/${THREAD}`, 'river-pilot-custom'),
    ).toThrow("That link isn't a river-pilot-custom:// link.");
  });

  it('reads the scheme and host in any case, a trailing slash, and ignores what it does not know', () => {
    expect(parseRiverPilotLink(`RIVER-PILOT://Thread/${THREAD}/?question=q&utm_source=page#card`)).toEqual({
      threadId: THREAD,
      questionId: 'q',
    });
    expect(parseRiverPilotLink(`  river-pilot://thread/a%20b\n`)).toEqual({ threadId: 'a b' });
  });

  it('reads a notification another copy hands over as a link to its thread', () => {
    // `notification_link` in src-tauri/src/links.rs. The app takes the target
    // out first; a copy from before that parses the link here.
    const target = '%7B%22threadId%22%3A%227d3c%22%7D';
    expect(parseRiverPilotLink(`river-pilot://thread/7d3c?notification=${target}`)).toEqual({
      threadId: '7d3c',
    });
  });

  it('says what is wrong with a malformed link', () => {
    expect(problem('https://example.com/thread/x')).toMatch(/isn't a river-pilot:\/\/ link/);
    const expected = 'Not a thread link: expected river-pilot://thread/<id>.';
    expect(problem('river-pilot:thread/x')).toBe(expected);
    expect(problem('river-pilot://')).toBe(expected);
    expect(problem('river-pilot://threads/x')).toBe(expected);
    expect(problem('river-pilot://thread')).toBe(expected);
    expect(problem('river-pilot://thread/')).toBe(expected);
    expect(problem(`river-pilot://thread/${THREAD}/q-1`)).toMatch(/Only a thread id may follow/);
    expect(problem(`river-pilot://thread/${THREAD}?question=`)).toMatch(/question= is empty/);
    expect(problem(`river-pilot://thread/${THREAD}?need=%20`)).toMatch(/need= is empty/);
    expect(problem(`river-pilot://thread/${THREAD}?question=a&question=b`)).toMatch(
      /more than one question/,
    );
    expect(problem(`river-pilot://thread/${THREAD}?need=a&need=b`)).toMatch(
      /more than one Needs-you item/,
    );
    expect(problem('river-pilot://thread/%E0%A4%A')).toMatch(/isn't encoded correctly/);
  });

  it("points a phone's pairing link at the phone", () => {
    expect(problem('river-pilot://pair?host=h&code=c')).toMatch(/phone pairing link/);
  });

  it('keeps every message short enough for one line of the status bar', () => {
    for (const raw of [
      'x',
      'river-pilot://pair',
      'river-pilot://thread',
      'river-pilot://thread/a/b',
      'river-pilot://thread/a?question=',
      'river-pilot://thread/a?need=x&need=y',
      'river-pilot://thread/%E0',
    ]) {
      expect(problem(raw)).not.toContain('\n');
      expect(problem(raw).length).toBeLessThanOrEqual(60);
    }
  });
});

const threads: Pick<Thread, 'id' | 'placement'>[] = [
  { id: THREAD, placement: 'active' },
  { id: 'retired', placement: 'retired' },
  { id: 'peer-thread', placement: 'active' },
];

function question(id: string, state: Item['state'], request: Partial<Item['request']> = {}): Item {
  return {
    id,
    threadId: THREAD,
    kind: 'question',
    text: '',
    state,
    request: { id, question: true, ...request },
  };
}

function need(fields: Partial<NeedsHuman> & Pick<NeedsHuman, 'id' | 'kind'>): NeedsHuman {
  return {
    dismissed: false,
    version: '',
    title: 'Title',
    url: '',
    threadId: THREAD,
    threadTitle: 'Thread',
    since: '2026-11-24T00:00:00Z',
    ...fields,
  };
}

const blocking = need({ id: `item:${THREAD}:ask-1`, kind: 'question', itemId: 'ask-1' });
const decision = need({
  id: `decision:${THREAD}:Which channel?`,
  kind: 'decision',
  itemId: 'notify-1',
  question: question('decision-q', 'pending', { blocking: false }),
});
const prApproval = need({
  id: `pr_approval:${THREAD}:https://github.com/o/r/pull/1:Merge`,
  kind: 'pr_approval',
  itemId: 'notify-2',
});
const peerQuestion = need({
  id: 'item:peer-thread:peer-ask',
  kind: 'question',
  threadId: 'peer-thread',
  itemId: 'peer-ask',
  ownerHost: 'other-host',
});
const needs = [blocking, decision, prApproval, peerQuestion];

describe('where a link goes', () => {
  it('opens a pending question at its card, with the Needs-you item that waits on it', () => {
    expect(planLink({ threadId: THREAD, questionId: 'ask-1' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      itemId: 'ask-1',
      needId: blocking.id,
    });
    expect(planLink({ threadId: THREAD, questionId: 'decision-q' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      itemId: 'decision-q',
      needId: decision.id,
    });
  });

  it("opens a linked host's thread the same way", () => {
    expect(planLink({ threadId: 'peer-thread', questionId: 'peer-ask' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: 'peer-thread',
      itemId: 'peer-ask',
      needId: peerQuestion.id,
    });
  });

  it('opens a Needs-you item at its question, or at what declared it', () => {
    expect(planLink({ threadId: THREAD, needId: decision.id }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      itemId: 'decision-q',
      needId: decision.id,
    });
    expect(planLink({ threadId: THREAD, needId: blocking.id }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      itemId: 'ask-1',
      needId: blocking.id,
    });
    expect(planLink({ threadId: THREAD, needId: prApproval.id }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      itemId: 'notify-2',
      needId: prApproval.id,
    });
  });

  it('opens a bare thread link at the thread', () => {
    expect(planLink({ threadId: THREAD }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
    });
  });

  it('opens the Status board, and says so, for a thread this window does not hold', () => {
    const plan = planLink({ threadId: 'gone', questionId: 'ask-1' }, threads, needs);
    expect(plan).toEqual({
      kind: 'needs',
      notice: "That thread isn't here: deleted, or on an unlinked host.",
    });
  });

  it('opens a retired thread, and says it is retired', () => {
    expect(planLink({ threadId: 'retired' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: 'retired',
      notice: 'This thread is retired.',
    });
  });

  it('looks for a question no Needs-you item waits on in the thread history', () => {
    expect(planLink({ threadId: THREAD, questionId: 'answered' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      find: 'answered',
    });
    // A pending question of another thread is not this thread's.
    expect(planLink({ threadId: THREAD, questionId: 'peer-ask' }, threads, needs)).toMatchObject({
      find: 'peer-ask',
    });
    expect(planLink({ threadId: 'retired', questionId: 'q' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: 'retired',
      find: 'q',
      notice: 'This thread is retired.',
    });
  });

  it('opens the thread, and says so, for a Needs-you item no longer open', () => {
    expect(planLink({ threadId: THREAD, needId: 'decision:gone' }, threads, needs)).toEqual({
      kind: 'thread',
      threadId: THREAD,
      notice: expect.stringMatching(/Needs-you item is no longer open/),
    });
  });
});

describe('what became of a question', () => {
  it('goes to a pending question without a notice', () => {
    expect(questionOutcome(question('q', 'pending'))).toEqual({ reveal: true });
  });

  it('goes to an answered, dismissed or skipped question and says which', () => {
    expect(questionOutcome(question('q', 'resolved'))).toEqual({
      reveal: true,
      notice: 'That question was already answered.',
    });
    expect(questionOutcome(question('q', 'resolved', { dismissed: true }))).toEqual({
      reveal: true,
      notice: 'That question was dismissed without an answer.',
    });
    expect(questionOutcome(question('q', 'resolved', { skipReason: 'replaced' }))).toEqual({
      reveal: true,
      notice: 'That question was closed without an answer.',
    });
    expect(questionOutcome({ ...question('a', 'resolved'), kind: 'approval' }).notice).toBe(
      'That approval was already decided.',
    );
  });

  it('says when the thread has no such question, or the id names a message', () => {
    expect(questionOutcome(undefined)).toEqual({
      reveal: false,
      notice: 'This thread has no question with that id.',
    });
    expect(questionOutcome({ ...question('m', 'complete'), kind: 'assistant' }).notice).toBe(
      'That link points to a message, not a question.',
    );
  });
});

describe('looking for a question in a thread history', () => {
  /** A thread of `count` items, `size` to a page, newest last. */
  function history(count: number, size: number, budget?: TranscriptCacheBudget) {
    const items = Array.from({ length: count }, (_, index) => ({
      ...question(`item-${index}`, 'resolved'),
      text: 'A question asked earlier in the thread',
      seq: index + 1,
    }));
    const reads: (number | undefined)[] = [];
    const cache = createTranscriptCache(async (threadId, before): Promise<TranscriptPage> => {
      reads.push(before);
      const end = before === undefined ? items.length : before - 1;
      const start = Math.max(0, end - size);
      return { threadId, items: items.slice(start, end), before: start > 0 ? start + 1 : null };
    }, budget);
    return { cache, reads };
  }

  it('keeps the pages it read while it reads, however small the cache', async () => {
    // Nothing idle may stay: unheld, each page would be evicted as it lands.
    const { cache, reads } = history(8, 2, { threads: 0, bytes: 0 });
    expect((await findTranscriptItem(cache, THREAD, 'item-1'))?.id).toBe('item-1');
    expect(reads).toEqual([undefined, 7, 5, 3]);
  });

  it('stops reading once the search no longer matters', async () => {
    const reads: (number | undefined)[] = [];
    let land: (() => void) | undefined;
    const cache = createTranscriptCache((threadId, before): Promise<TranscriptPage> => {
      reads.push(before);
      const seq = before === undefined ? 100 : before - 1;
      return new Promise((resolve) => {
        land = () =>
          resolve({
            threadId,
            items: [{ ...question(`item-${seq}`, 'resolved'), seq }],
            before: seq,
          });
      });
    });
    let wanted = true;
    const search = findTranscriptItem(cache, THREAD, 'item-0', () => wanted);
    await vi.waitFor(() => expect(reads).toEqual([undefined]));
    land!();
    await vi.waitFor(() => expect(reads).toEqual([undefined, 100]));
    // The user left the thread while the second page was on its way.
    wanted = false;
    land!();
    await expect(search).rejects.toBeInstanceOf(Superseded);
    expect(reads).toEqual([undefined, 100]);
  });

  it('reads back page by page until it finds the item', async () => {
    const { cache, reads } = history(10, 3);
    expect((await findTranscriptItem(cache, THREAD, 'item-2'))?.id).toBe('item-2');
    expect(reads).toEqual([undefined, 8, 5]);
    // The pages stay for the thread's chat.
    expect(cache.get(THREAD).items).toHaveLength(9);
  });

  it('answers nothing once the first page holds no such item', async () => {
    const { cache, reads } = history(5, 2);
    expect(await findTranscriptItem(cache, THREAD, 'missing')).toBeUndefined();
    expect(reads).toEqual([undefined, 4, 2]);
  });

  it('reads a page that failed before again when a later link looks', async () => {
    const items = Array.from({ length: 6 }, (_, index) => ({
      ...question(`item-${index}`, 'resolved'),
      seq: index + 1,
    }));
    let away: 'first' | 'older' | undefined = 'first';
    let reads = 0;
    const cache = createTranscriptCache(async (threadId, before): Promise<TranscriptPage> => {
      reads += 1;
      if (away === 'first' || (away === 'older' && before !== undefined))
        throw new Error('host away');
      const end = before === undefined ? items.length : before - 1;
      const start = Math.max(0, end - 2);
      return { threadId, items: items.slice(start, end), before: start > 0 ? start + 1 : null };
    });
    await expect(findTranscriptItem(cache, THREAD, 'item-0')).rejects.toThrow(/host away/);
    // The first page now reads, an older one still fails.
    away = 'older';
    await expect(findTranscriptItem(cache, THREAD, 'item-0')).rejects.toThrow(/host away/);
    expect(reads).toBe(3);
    // The host is back: the next link reads on from where the last stopped.
    away = undefined;
    expect((await findTranscriptItem(cache, THREAD, 'item-0'))?.id).toBe('item-0');
    expect(reads).toBe(5);
  });

  it('fails when a page cannot be read', async () => {
    const cache = createTranscriptCache(async () => {
      throw new Error('host away');
    });
    await expect(findTranscriptItem(cache, THREAD, 'q')).rejects.toThrow(/host away/);
  });
});
